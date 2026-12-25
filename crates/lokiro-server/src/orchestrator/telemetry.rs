use super::*;

#[derive(Debug, Clone)]
pub(super) struct ModelTelemetrySpec {
    pub(super) adapter_model: Option<String>, pub(super) configured_model: Option<String>, pub(super) requested_model: Option<String>,
    pub(super) effective_model: Option<String>, pub(super) fallback_tier: Option<String>, pub(super) resolved_model: Option<String>,
    pub(super) fallback_used: bool, pub(super) effort: Option<ReasoningEffort>,
}

const TELEMETRY_KEYS: &[&str] = &["model", "configured_model", "requested_model", "effective_model", "resolved_model", "fallback_tier", "fallback_used", "effort", "conversation_id", "provider", "transport"];
type SyncSignature = (Option<String>, Option<String>, bool, Option<String>);

pub(super) fn clean_non_empty_str(val: Option<&str>) -> Option<String> { val.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string) }
pub(super) fn extract_outcome_effective_model(outcome: &lokiro_runtime::ExecutionOutcome) -> Option<String> { outcome.raw_output.as_ref().and_then(|v| lokiro_core::read_first_nonempty_json_str(v, &["effective_model", "resolved_model"])) }

impl ModelTelemetrySpec {
    pub(super) fn apply_conversation_state(&mut self, event_model: Option<&str>) {
        let Some(c) = clean_non_empty_str(event_model) else { return; };
        self.effective_model = Some(c.clone());
        if self.requested_model.as_deref() != Some(c.as_str()) { if self.fallback_tier.as_deref() == Some(c.as_str()) { self.fallback_used = true; } else { self.resolved_model = Some(c); } }
    }
    pub(super) fn merge_raw_output(&mut self, raw: Option<&Value>, usage: Option<&LlmUsageStats>) {
        if let Some(v) = raw {
            for (slot, k) in [(&mut self.configured_model, "configured_model"), (&mut self.requested_model, "requested_model"), (&mut self.fallback_tier, "fallback_tier"), (&mut self.resolved_model, "resolved_model")] { if let Some(s) = read_nonempty_json_str(v, k) { *slot = Some(s); } }
            if let Some(b) = v.get("fallback_used").and_then(Value::as_bool) { self.fallback_used = b; }
            if let Some(s) = lokiro_core::read_first_nonempty_json_str(v, &["effective_model", "resolved_model", "model"]) { self.effective_model = Some(s); }
        }
        if let Some(s) = usage.and_then(|u| clean_non_empty_str(u.model.as_deref())) && self.effective_model.as_deref() != Some(s.as_str()) { self.effective_model = Some(s); }
    }
    pub(super) fn write_to_json_object(&self, obj: &mut serde_json::Map<String, Value>, conv_id: Option<&str>) {
        for (k, v) in [("model", json!(self.effective_model)), ("configured_model", json!(self.configured_model)), ("requested_model", json!(self.requested_model)), ("effective_model", json!(self.effective_model)), ("fallback_used", json!(self.fallback_used))] { obj.insert(k.into(), v); }
        for (k, v) in [("resolved_model", self.resolved_model.as_deref()), ("fallback_tier", self.fallback_tier.as_deref()), ("effort", self.effort.as_ref().map(ReasoningEffort::as_str))] { if let Some(s) = v { obj.insert(k.into(), json!(s)); } }
        if let Some(cid) = clean_non_empty_str(conv_id) { obj.insert("conversation_id".into(), json!(cid)); }
    }
}

pub(super) fn resolve_model_telemetry(provider: AgentProvider, transport: AgentTransport, raw_model: Option<String>, raw_effort: Option<ReasoningEffort>) -> ModelTelemetrySpec {
    let cfg = clean_non_empty_str(raw_model.as_deref());
    let (req, tier, effort) = match provider {
        AgentProvider::Antigravity => {
            let r = AntigravityConversationAdapter::resolve_model_with_effort(cfg.as_deref(), raw_effort);
            (if transport == AgentTransport::AntigravityCli { cfg.clone().or(Some(r.request_model)) } else { Some(r.request_model) }, Some(r.fallback_tier.as_str().into()), Some(raw_effort.unwrap_or(r.effective_effort)))
        }
        AgentProvider::Codex => (cfg.clone().or_else(|| (transport == AgentTransport::CodexApi).then(|| DEFAULT_CODEX_API_MODEL.into())), None, raw_effort),
        AgentProvider::Gemini => { let req = cfg.clone().or_else(|| Some(DEFAULT_GEMINI_MODEL.into())); (req.clone(), req.as_deref().and_then(find_antigravity_model_preset).map(|p| p.tier.as_str().into()), raw_effort) }
        AgentProvider::Mock | AgentProvider::Claude | AgentProvider::Custom => (cfg.clone(), None, raw_effort),
    };
    ModelTelemetrySpec { adapter_model: cfg.clone(), configured_model: cfg, requested_model: req.clone(), effective_model: req, fallback_tier: tier, resolved_model: None, fallback_used: false, effort }
}

#[derive(Debug, Clone)]
pub(super) struct RuntimeTelemetryState { pub(super) telemetry: ModelTelemetrySpec, pub(super) conversation_id: Option<String>, last_synced: SyncSignature }
impl RuntimeTelemetryState {
    pub(super) fn new(telemetry: ModelTelemetrySpec) -> Self { let sig = (telemetry.effective_model.clone(), telemetry.resolved_model.clone(), telemetry.fallback_used, None); Self { telemetry, conversation_id: None, last_synced: sig } }
    pub(super) fn mark_sync_needed(&mut self) -> Option<(ModelTelemetrySpec, Option<String>)> {
        let sig = (self.telemetry.effective_model.clone(), self.telemetry.resolved_model.clone(), self.telemetry.fallback_used, self.conversation_id.clone());
        if self.last_synced == sig { None } else { self.last_synced = sig; Some((self.telemetry.clone(), self.conversation_id.clone())) }
    }
    pub(super) fn merge_outcome(&mut self, outcome: &lokiro_runtime::ExecutionOutcome) {
        if let Some(cid) = outcome.raw_output.as_ref().and_then(|v| read_nonempty_json_str(v, "conversation_id")) { self.conversation_id = Some(cid); }
        self.telemetry.merge_raw_output(outcome.raw_output.as_ref(), outcome.usage.as_ref());
    }
}

#[derive(Clone)]
pub(super) struct TelemetryRelayContext { pub(super) transport: AgentTransport, pub(super) shared: Arc<tokio::sync::Mutex<RuntimeTelemetryState>>, pub(super) sync_agent_metadata: bool, pub(super) job_ids: Vec<String> }

pub(super) async fn sync_agent_model_telemetry(store: &lokiro_store::Store, agent_id: &str, telemetry: &ModelTelemetrySpec, conversation_id: Option<&str>) {
    let Ok(mut agent) = store.get_agent(agent_id).await else { return; };
    if !agent.metadata.is_object() { agent.metadata = json!({}); }
    if let Some(obj) = agent.metadata.as_object_mut() { telemetry.write_to_json_object(obj, conversation_id); }
    agent.last_heartbeat_at = Utc::now();
    let _ = store.register_agent(agent).await;
}

fn merge_telemetry_map(target: &mut serde_json::Map<String, Value>, source: Option<&serde_json::Map<String, Value>>) {
    if let Some(src) = source { for &k in TELEMETRY_KEYS { if !target.contains_key(k) && let Some(v) = src.get(k) { target.insert(k.into(), v.clone()); } } }
    if let Some(mv) = target.get("model").cloned().filter(|v| !v.is_null()) { target.entry("effective_model").or_insert_with(|| mv.clone()); target.entry("requested_model").or_insert(mv); }
}
fn apply_agent_telemetry_to_payload(payload: &mut Value, agent: &AgentInfo) {
    let Some(t) = payload.as_object_mut() else { return; };
    t.entry("provider").or_insert_with(|| json!(agent.provider));
    t.entry("transport").or_insert_with(|| json!(agent.transport));
    merge_telemetry_map(t, agent.metadata.as_object());
}
fn is_enrichable_event(ev: &AuditEvent) -> bool { matches!(ev.event_type.as_str(), "task.handoff" | "run.step_completed") }

pub(crate) async fn enrich_audit_events(store: &lokiro_store::Store, workspace_id: &str, events: &mut [AuditEvent]) {
    if !events.iter().any(is_enrichable_event) { return; }
    let agents: HashMap<String, AgentInfo> = store.list_agents(workspace_id).await.unwrap_or_default().into_iter().map(|a| (a.id.clone(), a)).collect();
    let mut fallback: HashMap<(Option<String>, Option<String>), serde_json::Map<String, Value>> = HashMap::new();
    for ev in events.iter() {
        if matches!(ev.event_type.as_str(), "orchestrator.step_dispatched" | "task.conversation_state") && let Some(src) = ev.payload.as_object() {
            let entry = fallback.entry((ev.task_id.clone(), ev.agent_id.clone())).or_default();
            for &k in TELEMETRY_KEYS { if let Some(v) = src.get(k) { entry.insert(k.into(), v.clone()); } }
        }
    }
    for ev in events.iter_mut().filter(|e| is_enrichable_event(e)) {
        if let Some(ref aid) = ev.agent_id && let Some(ag) = agents.get(aid) { apply_agent_telemetry_to_payload(&mut ev.payload, ag); }
        if let Some(src) = fallback.get(&(ev.task_id.clone(), ev.agent_id.clone())) && let Some(t) = ev.payload.as_object_mut() { merge_telemetry_map(t, Some(src)); }
    }
}
pub(crate) async fn enrich_audit_event(store: &lokiro_store::Store, event: &mut AuditEvent) {
    if is_enrichable_event(event) && let Some(ref aid) = event.agent_id && let Ok(ag) = store.get_agent(aid).await { apply_agent_telemetry_to_payload(&mut event.payload, &ag); }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn record_step_usage(
    state: &AppState, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>, step_id: Option<&str>, agent_id: Option<&str>,
    provider: AgentProvider, transport: AgentTransport, model_hint: Option<&str>, phase: &str, prompt: &str, outcome: &lokiro_runtime::ExecutionOutcome,
) {
    let mut s = outcome.usage.clone().unwrap_or_else(|| {
        let (i, o) = ((estimate_tokens(prompt) as u64).max(1), (estimate_tokens(&outcome.summary) as u64).max(1));
        LlmUsageStats { model: model_hint.map(Into::into), input_tokens: i, output_tokens: o, context_used_tokens: Some(i.saturating_add(o)), estimated: true, ..Default::default() }
    });
    let model = s.model.take().or_else(|| outcome.raw_output.as_ref().and_then(|v| lokiro_core::read_first_nonempty_json_str(v, &["effective_model", "resolved_model", "model"]))).or_else(|| clean_non_empty_str(model_hint)).unwrap_or_else(|| provider.as_str().into());
    if transport == AgentTransport::AntigravityConversation && let Some(cid) = outcome.raw_output.as_ref().and_then(|v| read_nonempty_json_str(v, "conversation_id")) {
        let b = crate::telemetry_sync::ConversationBinding { workspace_id: workspace_id.into(), primary_task_id: task_id.map(Into::into), candidate_task_ids: task_id.map(|t| vec![t.into()]).unwrap_or_default(), run_id: run_id.map(Into::into), agent_id: agent_id.map(Into::into), phase: phase.into(), fallback_model: Some(model.clone()) };
        if crate::telemetry_sync::sync_single_antigravity_conversation(&state.store, &cid, &b).await > 0 { return; }
    }
    let rec = LlmUsageRecord {
        id: String::new(), workspace_id: workspace_id.into(), run_id: run_id.map(Into::into), task_id: task_id.map(Into::into), step_id: step_id.map(Into::into), agent_id: agent_id.map(Into::into),
        provider, transport, model, phase: phase.into(), input_tokens: s.input_tokens, cache_read_tokens: s.cache_read_tokens, cache_write_tokens: s.cache_write_tokens, output_tokens: s.output_tokens,
        thinking_tokens: s.thinking_tokens, context_window: s.context_window, context_used_tokens: s.context_used_tokens, ttft_ms: s.ttft_ms, streaming_ms: s.streaming_ms, duration_ms: s.duration_ms,
        tool_calls_count: s.tool_calls_count, tool_exec_ms: s.tool_exec_ms, cost_usd: None, cache_savings_usd: None, estimated: s.estimated, metadata: json!({ "changed_files_count": outcome.changed_files.len() }), created_at: Utc::now(),
    };
    if let Err(err) = state.store.record_llm_usage(rec).await { tracing::warn!(error = %err, "failed to record step LLM usage telemetry"); }
}
