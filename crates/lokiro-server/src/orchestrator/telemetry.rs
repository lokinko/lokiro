use super::*;

#[derive(Debug, Clone)]
pub(super) struct ModelTelemetrySpec {
    pub(super) adapter_model: Option<String>,
    pub(super) configured_model: Option<String>,
    pub(super) requested_model: Option<String>,
    pub(super) effective_model: Option<String>,
    pub(super) fallback_tier: Option<String>,
    pub(super) resolved_model: Option<String>,
    pub(super) fallback_used: bool,
    pub(super) effort: Option<ReasoningEffort>,
}

const TELEMETRY_KEYS: &[&str] = &["model", "configured_model", "requested_model", "effective_model", "resolved_model", "fallback_tier", "fallback_used", "effort", "conversation_id", "provider", "transport"];

pub(super) fn clean_non_empty_str(val: Option<&str>) -> Option<String> { val.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string) }

impl ModelTelemetrySpec {
    pub(super) fn apply_conversation_state(&mut self, event_model: Option<&str>) {
        let Some(cleaned) = clean_non_empty_str(event_model) else { return; };
        self.effective_model = Some(cleaned.clone());
        if self.fallback_tier.as_deref() == Some(cleaned.as_str())
            && self.requested_model.as_deref() != Some(cleaned.as_str())
        { self.fallback_used = true; } else if self.requested_model.as_deref() != Some(cleaned.as_str()) { self.resolved_model = Some(cleaned); }
    }

    pub(super) fn merge_raw_output(&mut self, raw: Option<&Value>, usage: Option<&LlmUsageStats>) {
        if let Some(v) = raw {
            for (slot, key) in [
                (&mut self.configured_model, "configured_model"), (&mut self.requested_model, "requested_model"), (&mut self.fallback_tier, "fallback_tier"), (&mut self.resolved_model, "resolved_model"),
            ] {
                if let Some(s) = read_nonempty_json_str(v, key) { *slot = Some(s); }
            }
            if let Some(b) = v.get("fallback_used").and_then(Value::as_bool) { self.fallback_used = b; }
            if let Some(s) = lokiro_core::read_first_nonempty_json_str(v, &["effective_model", "resolved_model", "model"]) {
                self.effective_model = Some(s);
            }
        }
        if let Some(s) = usage.and_then(|u| clean_non_empty_str(u.model.as_deref()))
            && self.effective_model.as_deref() != Some(s.as_str())
        { self.effective_model = Some(s); }
    }

    pub(super) fn write_to_json_object(&self, obj: &mut serde_json::Map<String, Value>, conv_id: Option<&str>) {
        obj.insert("model".into(), json!(self.effective_model));
        obj.insert("configured_model".into(), json!(self.configured_model));
        obj.insert("requested_model".into(), json!(self.requested_model));
        obj.insert("effective_model".into(), json!(self.effective_model));
        obj.insert("fallback_used".into(), json!(self.fallback_used));
        if let Some(ref r) = self.resolved_model { obj.insert("resolved_model".into(), json!(r)); }
        if let Some(ref t) = self.fallback_tier { obj.insert("fallback_tier".into(), json!(t)); }
        if let Some(eff) = self.effort { obj.insert("effort".into(), json!(eff.as_str())); }
        if let Some(cid) = clean_non_empty_str(conv_id) { obj.insert("conversation_id".into(), json!(cid)); }
    }
}

pub(super) fn resolve_model_telemetry(provider: AgentProvider, transport: AgentTransport, raw_model: Option<String>, raw_effort: Option<ReasoningEffort>) -> ModelTelemetrySpec {
    let configured_model = clean_non_empty_str(raw_model.as_deref());
    let (requested, fallback_tier, effort) = match provider {
        AgentProvider::Antigravity => {
            let res = AntigravityConversationAdapter::resolve_model_with_effort(configured_model.as_deref(), raw_effort);
            let req = match transport { AgentTransport::AntigravityCli => configured_model.clone().or(Some(res.request_model)), _ => Some(res.request_model) };
            (req, Some(res.fallback_tier.as_str().to_string()), Some(raw_effort.unwrap_or(res.effective_effort)))
        }
        AgentProvider::Codex => (configured_model.clone().or_else(|| (transport == AgentTransport::CodexApi).then(|| DEFAULT_CODEX_API_MODEL.to_string())), None, raw_effort),
        AgentProvider::Gemini => {
            let req = configured_model.clone().or_else(|| Some(DEFAULT_GEMINI_MODEL.to_string()));
            let tier = req.as_deref().and_then(find_antigravity_model_preset).map(|p| p.tier.as_str().to_string());
            (req, tier, raw_effort)
        }
        AgentProvider::Mock | AgentProvider::Claude | AgentProvider::Custom => (configured_model.clone(), None, raw_effort),
    };
    ModelTelemetrySpec { adapter_model: configured_model.clone(), configured_model, requested_model: requested.clone(), effective_model: requested, fallback_tier, resolved_model: None, fallback_used: false, effort }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AgentSyncSignature {
    pub(super) effective_model: Option<String>,
    pub(super) resolved_model: Option<String>,
    pub(super) fallback_used: bool,
    pub(super) conversation_id: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct RuntimeTelemetryState { pub(super) telemetry: ModelTelemetrySpec, pub(super) conversation_id: Option<String>, pub(super) last_synced_signature: Option<AgentSyncSignature> }

impl RuntimeTelemetryState {
    pub(super) fn new(telemetry: ModelTelemetrySpec) -> Self {
        let sig = AgentSyncSignature { effective_model: telemetry.effective_model.clone(), resolved_model: telemetry.resolved_model.clone(), fallback_used: telemetry.fallback_used, conversation_id: None };
        Self { telemetry, conversation_id: None, last_synced_signature: Some(sig) }
    }

    pub(super) fn current_signature(&self) -> AgentSyncSignature {
        AgentSyncSignature { effective_model: self.telemetry.effective_model.clone(), resolved_model: self.telemetry.resolved_model.clone(), fallback_used: self.telemetry.fallback_used, conversation_id: self.conversation_id.clone() }
    }

    pub(super) fn mark_sync_needed(&mut self) -> Option<(ModelTelemetrySpec, Option<String>)> {
        let sig = self.current_signature();
        if self.last_synced_signature.as_ref() == Some(&sig) { None } else { self.last_synced_signature = Some(sig); Some((self.telemetry.clone(), self.conversation_id.clone())) }
    }

    pub(super) fn merge_outcome(&mut self, outcome: &lokiro_runtime::ExecutionOutcome) {
        if let Some(cid) = outcome.raw_output.as_ref().and_then(|v| read_nonempty_json_str(v, "conversation_id")) { self.conversation_id = Some(cid); }
        self.telemetry.merge_raw_output(outcome.raw_output.as_ref(), outcome.usage.as_ref());
    }
}

#[derive(Clone)]
pub(super) struct TelemetryRelayContext {
    pub(super) transport: AgentTransport,
    pub(super) shared: Arc<tokio::sync::Mutex<RuntimeTelemetryState>>,
    pub(super) sync_agent_metadata: bool,
    pub(super) job_ids: Vec<String>,
}

pub(super) async fn sync_agent_model_telemetry(store: &lokiro_store::Store, agent_id: &str, telemetry: &ModelTelemetrySpec, conversation_id: Option<&str>) {
    let Ok(mut agent) = store.get_agent(agent_id).await else { return; };
    if !agent.metadata.is_object() { agent.metadata = json!({}); }
    if let Some(obj) = agent.metadata.as_object_mut() { telemetry.write_to_json_object(obj, conversation_id); }
    agent.last_heartbeat_at = Utc::now();
    let _ = store.register_agent(agent).await;
}

pub(super) fn copy_telemetry_keys_from_map(target: &mut serde_json::Map<String, Value>, source: &serde_json::Map<String, Value>) {
    for key in TELEMETRY_KEYS { if !target.contains_key(*key) && let Some(val) = source.get(*key) { target.insert((*key).to_string(), val.clone()); } }
}

pub(super) fn backfill_model_aliases(target: &mut serde_json::Map<String, Value>) {
    if let Some(model_val) = target.get("model").cloned().filter(|v| !v.is_null()) {
        target.entry("effective_model").or_insert_with(|| model_val.clone());
        target.entry("requested_model").or_insert(model_val);
    }
}

pub(super) fn apply_agent_telemetry_to_payload(payload: &mut Value, agent: &AgentInfo) {
    let Some(target) = payload.as_object_mut() else { return; };
    target.entry("provider").or_insert_with(|| json!(agent.provider));
    target.entry("transport").or_insert_with(|| json!(agent.transport));
    if let Some(meta) = agent.metadata.as_object() { copy_telemetry_keys_from_map(target, meta); }
    backfill_model_aliases(target);
}

pub(crate) async fn enrich_audit_events(store: &lokiro_store::Store, workspace_id: &str, events: &mut [AuditEvent]) {
    if !events.iter().any(|ev| matches!(ev.event_type.as_str(), "task.handoff" | "run.step_completed")) { return; }
    let agent_map: HashMap<String, AgentInfo> = store.list_agents(workspace_id).await.unwrap_or_default().into_iter().map(|a| (a.id.clone(), a)).collect();

    let mut fallback: HashMap<(Option<String>, Option<String>), serde_json::Map<String, Value>> = HashMap::new();
    for ev in events.iter() {
        if matches!(ev.event_type.as_str(), "orchestrator.step_dispatched" | "task.conversation_state")
            && let Some(src) = ev.payload.as_object()
        {
            let entry = fallback.entry((ev.task_id.clone(), ev.agent_id.clone())).or_default();
            for key in TELEMETRY_KEYS { if let Some(v) = src.get(*key) { entry.insert((*key).to_string(), v.clone()); } }
        }
    }
    for ev in events.iter_mut() {
        if !matches!(ev.event_type.as_str(), "task.handoff" | "run.step_completed") { continue; }
        if let Some(ref aid) = ev.agent_id && let Some(agent) = agent_map.get(aid) { apply_agent_telemetry_to_payload(&mut ev.payload, agent); }
        if let Some(src) = fallback.get(&(ev.task_id.clone(), ev.agent_id.clone()))
            && let Some(target) = ev.payload.as_object_mut()
        { copy_telemetry_keys_from_map(target, src); backfill_model_aliases(target); }
    }
}

pub(crate) async fn enrich_audit_event(store: &lokiro_store::Store, event: &mut AuditEvent) {
    if !matches!(event.event_type.as_str(), "task.handoff" | "run.step_completed") { return; }
    if let Some(ref aid) = event.agent_id && let Ok(agent) = store.get_agent(aid).await {
        apply_agent_telemetry_to_payload(&mut event.payload, &agent);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn record_step_usage(
    state: &AppState, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>, step_id: Option<&str>, agent_id: Option<&str>, provider: AgentProvider, transport: AgentTransport,
    model_hint: Option<&str>, phase: &str, prompt: &str, outcome: &lokiro_runtime::ExecutionOutcome,
) {
    let mut stats = outcome.usage.clone().unwrap_or_else(|| {
        let est_in = (estimate_tokens(prompt) as u64).max(1);
        let est_out = (estimate_tokens(&outcome.summary) as u64).max(1);
        LlmUsageStats { model: model_hint.map(ToString::to_string), input_tokens: est_in, output_tokens: est_out, context_used_tokens: Some(est_in.saturating_add(est_out)), estimated: true, ..Default::default() }
    });
    let resolved_model = stats.model.take().or_else(|| outcome.raw_output.as_ref().and_then(|v| lokiro_core::read_first_nonempty_json_str(v, &["effective_model", "resolved_model", "model"]))).or_else(|| clean_non_empty_str(model_hint)).unwrap_or_else(|| provider.as_str().to_string());

    if transport == AgentTransport::AntigravityConversation
        && let Some(conv_id) = outcome.raw_output.as_ref().and_then(|v| read_nonempty_json_str(v, "conversation_id"))
    {
        let binding = crate::telemetry_sync::ConversationBinding {
            workspace_id: workspace_id.to_string(), primary_task_id: task_id.map(ToString::to_string),
            candidate_task_ids: task_id.map(|t| vec![t.to_string()]).unwrap_or_default(), run_id: run_id.map(ToString::to_string), agent_id: agent_id.map(ToString::to_string), phase: phase.to_string(), fallback_model: Some(resolved_model.clone()),
        };
        if crate::telemetry_sync::sync_single_antigravity_conversation(&state.store, &conv_id, &binding).await > 0 { return; }
    }

    let record = LlmUsageRecord {
        id: String::new(), workspace_id: workspace_id.to_string(), run_id: run_id.map(ToString::to_string), task_id: task_id.map(ToString::to_string), step_id: step_id.map(ToString::to_string),
        agent_id: agent_id.map(ToString::to_string), provider, transport, model: resolved_model, phase: phase.to_string(), input_tokens: stats.input_tokens, cache_read_tokens: stats.cache_read_tokens,
        cache_write_tokens: stats.cache_write_tokens, output_tokens: stats.output_tokens, thinking_tokens: stats.thinking_tokens, context_window: stats.context_window,
        context_used_tokens: stats.context_used_tokens, ttft_ms: stats.ttft_ms, streaming_ms: stats.streaming_ms, duration_ms: stats.duration_ms, tool_calls_count: stats.tool_calls_count, tool_exec_ms: stats.tool_exec_ms,
        cost_usd: None, cache_savings_usd: None, estimated: stats.estimated, metadata: json!({ "changed_files_count": outcome.changed_files.len() }), created_at: Utc::now(),
    };
    if let Err(err) = state.store.record_llm_usage(record).await { tracing::warn!(error = %err, "failed to record step LLM usage telemetry"); }
}
