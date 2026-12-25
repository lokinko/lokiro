use super::*;

const OVERLY_LONG_TITLE_THRESHOLD_UNITS: usize = 44;

fn title_char_display_width(ch: char) -> usize {
    match ch as u32 { 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE10..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x2FA1F => 2, _ => 1 }
}

fn title_display_width(s: &str) -> usize { s.chars().map(title_char_display_width).sum() }

fn strip_redundant_task_title_prefixes(raw: &str) -> String {
    let mut current = raw.trim().to_string();
    loop {
        let lower = current.to_ascii_lowercase();
        let next = if let Some(rest) = current.strip_prefix('[') && let Some(close) = rest.find(']') {
            let tail = rest[close + 1..].trim_start();
            let tl = tail.to_ascii_lowercase();
            ["lokiro:", "lokiro：", "lokiro shared", "summarize approval:"].iter().any(|p| tl.starts_with(p)).then(|| tail.to_string())
        } else if lower.starts_with("lokiro shared") && let Some(colon) = current.find([':', '：']) && colon <= 48 {
            Some(current[colon + current[colon..].chars().next().map(char::len_utf8).unwrap_or(1)..].trim_start().to_string())
        } else {
            ["lokiro:", "lokiro：", "summarize approval:"].iter().find(|&&p| lower.starts_with(p)).map(|p| current[p.len()..].trim_start().to_string())
        };
        match next { Some(s) if s != current => current = s, _ => break }
    }
    current
}

fn strip_leading_list_marker(raw: &str) -> &str {
    let s = raw.trim_start();
    if let Some(rest) = ["- ", "* ", "• "].iter().find_map(|p| s.strip_prefix(p)) { return rest.trim_start(); }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&digits) && digits < s.len() && let Some(tail) = [". ", ") ", "、"].iter().find_map(|p| s[digits..].strip_prefix(p)) { return tail.trim_start(); }
    s
}

/// Returns `true` when a task title exceeds the concise readability threshold (`> 44` visual width units) or contains multiline / multi-sentence prose.
pub fn is_overly_long_task_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() { return false; }
    if trimmed.lines().filter(|l| !l.trim().is_empty()).count() > 1 { return true; }
    let width = title_display_width(trimmed);
    width > OVERLY_LONG_TITLE_THRESHOLD_UNITS || (width > 30 && trimmed.char_indices().any(|(idx, ch)| {
        let next = idx + ch.len_utf8();
        (matches!(ch, '。' | '！' | '？') || (matches!(ch, '.' | '!' | '?') && trimmed[next..].starts_with(char::is_whitespace))) && !trimmed[next..].trim().is_empty()
    }))
}

/// Compacts a raw task title or requirement text to fit cleanly within `max_units` display width units.
pub fn compact_readable_title(raw: &str, max_units: usize) -> String {
    let max_units = max_units.max(8);
    let collapsed = raw.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
    let no_prefix = strip_redundant_task_title_prefixes(&collapsed);
    let cleaned = strip_leading_list_marker(&no_prefix).trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '「' | '」')).trim();
    if cleaned.is_empty() { return "Untitled Task".into(); }
    if title_display_width(cleaned) <= max_units { return cleaned.into(); }

    let (min_sent, min_pause) = (max_units * 38 / 100, max_units * 45 / 100);
    let (mut units, mut sent_cut, mut pause_cut, mut word_cut, mut budget_end, mut prev_char) = (0usize, None, None, None, 0usize, None);
    for (idx, ch) in cleaned.char_indices() {
        let w = title_char_display_width(ch);
        if units + w > max_units { break; }
        units += w;
        let next = idx + ch.len_utf8();
        if units <= max_units.saturating_sub(1) { budget_end = next; }
        if units >= min_sent && (matches!(ch, '。' | '！' | '？' | '；' | ';') || (matches!(ch, '.' | '!' | '?') && cleaned[next..].starts_with(char::is_whitespace))) { sent_cut = Some(idx); }
        else if units >= min_pause && matches!(ch, '，' | '、' | ',' | '：' | ':' | '—' | '–') { pause_cut = Some(idx); }
        else if units >= min_sent && ch.is_whitespace() && prev_char.is_some_and(|p: char| !p.is_whitespace()) { word_cut = Some(idx); }
        prev_char = Some(ch);
    }
    fn trim_punct(s: &str) -> &str { s.trim().trim_end_matches([',', '.', ';', ':', '-', '—', '–', '，', '。', '；', '：', '、']).trim() }
    if let Some(cut) = sent_cut.or(pause_cut) { let cand = trim_punct(&cleaned[..cut]); if !cand.is_empty() { return cand.into(); } }
    let mut slice = &cleaned[..budget_end];
    if cleaned[budget_end..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) && let Some(wc) = word_cut && wc <= budget_end { slice = &cleaned[..wc]; }
    let trimmed = trim_punct(slice);
    if trimmed.is_empty() { "Untitled Task".into() } else { format!("{trimmed}…") }
}

fn validate_generated_title_candidate(candidate: &str) -> Option<String> {
    const EXACT: &[&str] = &["new conversation", "untitled", "untitled conversation", "untitled task", "conversation", "antigravity conversation", "done", "completed", "complete", "decomposed", "finished", "success", "succeeded", "ok", "running", "starting", "idle", "error", "failed", "cancelled", "canceled", "none", "n/a", "pending"];
    const PREFIX: &[&str] = &["lokiro", "[", "{", "```", "http://", "https://", "error:", "failed:", "antigravity conversation ", "summarize approval:", "you are ", "parent title:", "task ", "## ", "### ", "created "];
    const SUBSTR: &[&str] = &["lokiro:", "lokiro：", "lokiro shared", "{\"subtasks\""];

    let raw = candidate.trim();
    if raw.is_empty() || raw.contains(['\n', '\r']) { return None; }
    let cleaned = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '「' | '」')).trim();
    if !(4..=56).contains(&title_display_width(cleaned)) { return None; }
    let lower = cleaned.to_ascii_lowercase();
    (!EXACT.contains(&lower.as_str()) && !PREFIX.iter().any(|p| lower.starts_with(p)) && !SUBSTR.iter().any(|s| lower.contains(s))).then(|| cleaned.to_string())
}

pub(super) fn extract_generated_title_from_conversation(payload: &Value) -> Option<String> {
    let conv = payload.get("conversation").unwrap_or(payload);
    [conv.get("title"), conv.get("state").and_then(|s| s.get("title")), conv.get("state").and_then(|s| s.get("summary"))]
        .into_iter().flatten().filter_map(Value::as_str).find_map(validate_generated_title_candidate)
}

pub(super) fn extract_generated_title_from_raw_output(raw: &Value) -> Option<String> {
    raw.get("generated_title").and_then(Value::as_str).and_then(validate_generated_title_candidate).or_else(|| raw.get("conversation").and_then(extract_generated_title_from_conversation))
}

pub(super) fn extract_generated_title_from_outcome(outcome: &lokiro_runtime::ExecutionOutcome) -> Option<String> { outcome.raw_output.as_ref().and_then(extract_generated_title_from_raw_output) }

/// Non-destructively records a valid native generated conversation title on a task node.
pub(super) async fn maybe_sync_generated_task_title(store: &lokiro_store::Store, task_id: &str, candidate: &str, source: &str) -> bool {
    let Some(clean_title) = validate_generated_title_candidate(candidate) else { return false; };
    let Ok(task) = store.get_task(task_id).await else { return false; };
    let mut map = match task.metadata { Value::Object(m) => m, _ => serde_json::Map::new() };
    let prev_gen = map.get("conversation_generated_title").and_then(Value::as_str).map(ToString::to_string);
    let manually_edited = map.get("title_manually_edited").and_then(Value::as_bool).unwrap_or(false);
    let already_compacted = map.get("title_auto_compacted").and_then(Value::as_bool).unwrap_or(false);
    let prev_src = map.get("conversation_generated_title_source").and_then(Value::as_str).unwrap_or("");
    let can_upgrade = already_compacted && !manually_edited && matches!(source, "conversation_completed" | "shared_conversation_completed" | "execution_outcome" | "shared_execution_outcome" | "decompose_outcome") && matches!(prev_src, "conversation_state" | "shared_conversation_state");
    let should_replace = !manually_edited && task.title.trim() != clean_title && ((!already_compacted && is_overly_long_task_title(&task.title)) || can_upgrade);
    if prev_gen.as_deref() == Some(clean_title.as_str()) && !should_replace { return false; }

    map.insert("conversation_generated_title".into(), json!(clean_title));
    map.insert("conversation_generated_title_source".into(), json!(source));
    let (next_title, next_description) = if should_replace {
        map.entry("original_title".to_string()).or_insert_with(|| json!(task.title));
        map.insert("title_auto_compacted".into(), json!(true));
        (Some(clean_title), task.description.trim().is_empty().then(|| task.title.clone()))
    } else { (None, None) };
    store.update_task(task_id, TaskUpdatePatch { title: next_title, description: next_description, metadata: Some(Value::Object(map)), expected_version: None, ..Default::default() }).await.is_ok()
}

/// Structured AI conclusion summary stored in `approvals.payload_json["ai_summary"]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalAiSummary {
    pub conclusion: String, #[serde(default)] pub highlights: Vec<String>, #[serde(default)] pub verification: String, #[serde(default)] pub risks: Vec<String>,
    pub recommendation: String, #[serde(default)] pub recommendation_reason: String, #[serde(default)] pub provider: String, #[serde(default)] pub model: String, pub generated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SubmitApprovalSummaryInput {
    pub conclusion: String, #[serde(default)] pub highlights: Vec<String>, #[serde(default)] pub verification: Option<String>, #[serde(default)] pub risks: Vec<String>,
    #[serde(default)] pub recommendation: Option<String>, #[serde(default)] pub recommendation_reason: Option<String>, #[serde(default)] pub provider: Option<String>, #[serde(default)] pub model: Option<String>,
}

fn normalize_recommendation(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("reject" | "rejected" | "decline") => "reject".into(),
        Some("continue" | "supplement" | "revise" | "request_changes") => "continue".into(),
        _ => "approve".into(),
    }
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= max_chars { t.into() } else { format!("{}…", t.chars().take(max_chars.saturating_sub(1)).collect::<String>()) }
}

pub(super) fn extract_json_object_str(raw: &str) -> Option<&str> {
    let t = raw.trim();
    if t.starts_with('{') && t.ends_with('}') { return Some(t); }
    if let Some(s) = t.find("```json") && let Some(e) = t[s + 7..].find("```") {
        let inner = t[s + 7..s + 7 + e].trim();
        if inner.starts_with('{') && inner.ends_with('}') { return Some(inner); }
    }
    let (s, e) = (t.find('{')?, t.rfind('}')?);
    (e > s).then_some(&t[s..=e])
}

fn extract_fallback_fields(approval: &ApprovalRequest, language: &str, linked_task: Option<&TaskNode>, diff_summary: Option<&str>) -> (String, Vec<String>, String, Vec<String>, String, String) {
    let is_en = language.eq_ignore_ascii_case("en");
    let raw_handoff = approval.payload.get("handoff_summary").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        .or_else(|| { let d = approval.description.trim(); (!d.is_empty()).then_some(d) }).unwrap_or(approval.title.as_str());
    let conclusion = truncate_chars(raw_handoff.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(approval.title.as_str()), 220);

    let mut highlights = Vec::new();
    for line in raw_handoff.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
        if cleaned.len() >= 12 && highlights.len() < 4 && !highlights.iter().any(|h| h == cleaned) { highlights.push(truncate_chars(cleaned, 140)); }
    }
    if highlights.is_empty() && let Some(t) = linked_task { highlights.push(if is_en { format!("Task: {}", t.title) } else { format!("关联任务：{}", t.title) }); }

    let lower_all = format!("{raw_handoff}\n{}", diff_summary.unwrap_or_default()).to_ascii_lowercase();
    let verification = if let Some(line) = raw_handoff.lines().find(|l| { let ll = l.to_ascii_lowercase(); ["test", "passed", "clippy", "typecheck", "build"].iter().any(|k| ll.contains(k)) || l.contains("通过") || l.contains("验证") }) {
        truncate_chars(line, 180)
    } else if let Some(diff) = diff_summary.map(str::trim).filter(|s| !s.is_empty()) {
        let n = diff.lines().count();
        if is_en { format!("Diff captured ({n} lines); no explicit test output detected.") } else { format!("已捕获代码变更（{n} 行）；正文未包含显式测试结果。") }
    } else if is_en { "No explicit test or verification log mentioned.".into() } else { "未在交付文本中检测到明确的测试/构建验证记录。".into() };

    let mut risks = Vec::new();
    let (trimmed_h, has_diff) = (raw_handoff.trim(), diff_summary.map(str::trim).is_some_and(|s| !s.is_empty()));
    let looks_like_echo = trimmed_h.starts_with("You are executing Lokiro workflow task") || trimmed_h.starts_with("Lokiro Workspace `");
    let looks_too_sparse = !has_diff && trimmed_h.chars().count() < 6;
    if looks_like_echo { risks.push(if is_en { "Agent handoff summary appears to echo the task prompt." } else { "交付内容疑似回显任务提示词，建议确认实际产出。" }.into()); }
    else if looks_too_sparse { risks.push(if is_en { "Agent handoff summary is very sparse with no captured diff." } else { "交付摘要过短且未捕获代码变更，建议确认实际产出。" }.into()); }
    if ["fail", "error", "panic"].iter().any(|k| lower_all.contains(k)) { risks.push(if is_en { "Failure or error keywords detected in payload." } else { "交付文本中出现失败/错误关键词，请重点核对。" }.into()); }

    let (rec, reason) = if looks_like_echo || looks_too_sparse || !risks.is_empty() {
        ("continue".into(), if is_en { "Recommend reviewing details or requesting a supplemental pass before final approval." } else { "建议补充具体验收/修改要求后继续推进，或核对原始详情。" }.into())
    } else {
        ("approve".into(), if is_en { "Deliverable summary is clear with no obvious blockers." } else { "交付结论清晰且未发现明显阻塞风险，可确认批准。" }.into())
    };
    (conclusion, highlights, verification, risks, rec, reason)
}

#[allow(clippy::too_many_arguments)]
fn parse_ai_summary_from_output(raw_output: &str, approval: &ApprovalRequest, language: &str, linked_task: Option<&TaskNode>, diff_summary: Option<&str>, provider: &str, model: &str, now_str: &str) -> ApprovalAiSummary {
    let (fb_conc, fb_high, fb_ver, fb_risk, fb_rec, fb_reason) = extract_fallback_fields(approval, language, linked_task, diff_summary);
    if let Some(json_slice) = extract_json_object_str(raw_output) && let Ok(v) = serde_json::from_str::<Value>(json_slice) && let Some(conc) = read_nonempty_json_str(&v, "conclusion") {
        let str_arr = |k| v.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).collect::<Vec<_>>());
        return ApprovalAiSummary {
            conclusion: conc, highlights: str_arr("highlights").filter(|a| !a.is_empty()).unwrap_or(fb_high),
            verification: read_nonempty_json_str(&v, "verification").unwrap_or(fb_ver), risks: str_arr("risks").unwrap_or(fb_risk),
            recommendation: normalize_recommendation(v.get("recommendation").and_then(Value::as_str)), recommendation_reason: read_nonempty_json_str(&v, "recommendation_reason").unwrap_or(fb_reason),
            provider: provider.into(), model: model.into(), generated_at: now_str.into(),
        };
    }
    let t = raw_output.trim();
    let generic = t.is_empty() || t.starts_with("Antigravity conversation ") || t.starts_with("You are summarizing ");
    ApprovalAiSummary { conclusion: if generic { fb_conc } else { truncate_chars(t, 420) }, highlights: fb_high, verification: fb_ver, risks: fb_risk, recommendation: fb_rec, recommendation_reason: fb_reason, provider: provider.into(), model: model.into(), generated_at: now_str.into() }
}

fn make_synthetic_task(id: String, workspace_id: &str, title: String, isolation_mode: IsolationMode, override_cfg: Option<&OrchestratorModelOverride>, now: chrono::DateTime<Utc>) -> TaskNode {
    TaskNode {
        id, workspace_id: workspace_id.into(), title, description: String::new(), status: TaskStatus::Ready, priority: 0, isolation_mode, approval_policy: ApprovalPolicy::None,
        discovery_policy: Default::default(), write_scope: Vec::new(), read_scope: Vec::new(), context_doc_ids: Vec::new(), assigned_agent_id: None,
        preferred_provider: override_cfg.and_then(|o| o.provider), created_by_type: TaskAuthorType::Human, created_by_id: "human_director".into(),
        parent_task_id: None, kanban_column: "ready".into(), position_x: 0.0, position_y: 0.0, version: 1, metadata: Value::Object(Default::default()), created_at: now, updated_at: now,
    }
}

struct SyntheticModelCall<'a> {
    workspace_id: &'a str, workspace_root: &'a Path, run_id: Option<&'a str>, task_id: Option<&'a str>, step_id: &'a str, agent_id: &'a str,
    phase: &'a str, cache_key: String, task: TaskNode, prompt: String, system_prompt: String,
}

async fn execute_synthetic_model_call(state: &AppState, binding: ResolvedLiveBinding, call: SyntheticModelCall<'_>) -> LokiroResult<(lokiro_runtime::ExecutionOutcome, String, AgentProvider)> {
    let Some(adapter) = binding.adapter else { unreachable!("checked by caller") };
    let (events_tx, _events_rx) = mpsc::channel(32);
    let mut meta = Value::Object(Default::default());
    let resolved_ws_root = enrich_workspace_exec_metadata(state, &mut meta, call.workspace_id, call.workspace_root).await;
    let prompt_for_usage = format!("{}\n\n{}", call.system_prompt, call.prompt);
    let ctx = ExecutionContext {
        workspace_id: call.workspace_id.into(), run_id: call.run_id.map(ToString::to_string), step_id: call.step_id.into(), agent_id: call.agent_id.into(), task: call.task,
        workspace_root: resolved_ws_root.clone(), working_dir: resolved_ws_root, mcp_server_url: None, prompt: call.prompt, system_prompt: Some(call.system_prompt),
        session_continuation: None, cache_key: Some(call.cache_key), conversation_history: Vec::new(), model: binding.model.clone(), effort: binding.effort, approval_handler: None, metadata: meta,
    };
    let outcome = adapter.execute(ctx, events_tx).await?;
    record_antigravity_project_outcome(state, call.workspace_id, call.run_id, call.task_id, Some(call.agent_id), call.phase, &outcome).await;
    let eff_model = extract_outcome_effective_model(&outcome).or(binding.model).unwrap_or_else(|| binding.provider.as_str().to_string());
    record_step_usage(state, call.workspace_id, call.run_id, call.task_id, Some(call.step_id), Some(call.agent_id), binding.provider, binding.transport, Some(&eff_model), call.phase, &prompt_for_usage, &outcome).await;
    Ok((outcome, eff_model, binding.provider))
}

/// Persists an externally submitted structured summary (e.g., from Antigravity conversation callback).
pub async fn submit_approval_summary(state: &AppState, approval_id: &str, input: SubmitApprovalSummaryInput) -> LokiroResult<(ApprovalRequest, ApprovalAiSummary)> {
    let conclusion = input.conclusion.trim();
    if conclusion.is_empty() { return Err(LokiroError::Validation("summary conclusion cannot be empty".into())); }
    let clean_vec = |v: Vec<String>| v.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let summary = ApprovalAiSummary {
        conclusion: conclusion.into(), highlights: clean_vec(input.highlights), verification: input.verification.unwrap_or_default().trim().into(),
        risks: clean_vec(input.risks), recommendation: normalize_recommendation(input.recommendation.as_deref()), recommendation_reason: input.recommendation_reason.unwrap_or_default().trim().into(),
        provider: input.provider.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "antigravity".into()),
        model: input.model.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| DEFAULT_ANTIGRAVITY_MODEL.into()), generated_at: Utc::now().to_rfc3339(),
    };
    let updated = state.store.update_approval_ai_summary(approval_id, serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?).await?;
    Ok((updated, summary))
}

/// Summarizes an approval item using the selected/configured model (or fast local fallback) and caches the result.
pub async fn summarize_approval_with_model(
    state: &AppState, approval_id: &str, override_cfg: Option<&OrchestratorModelOverride>, language: Option<&str>, use_mock: bool,
) -> LokiroResult<(ApprovalRequest, ApprovalAiSummary)> {
    let (started_at, approval) = (Utc::now(), state.store.get_approval(approval_id).await?);
    let workspace = state.store.get_workspace(&approval.workspace_id).await?;
    let (workspace_root, lang) = (Path::new(&workspace.root_path), language.unwrap_or("zh"));
    let linked_task = match approval.task_id.as_deref() { Some(tid) => state.store.get_task(tid).await.ok(), None => None };
    let run_step = match (&approval.run_id, &approval.task_id) { (Some(rid), Some(tid)) => state.store.list_run_steps(rid).await.ok().and_then(|s| s.into_iter().find(|x| x.task_id == *tid)), _ => None };
    let proposal_detail = match approval.payload.get("proposal_id").and_then(Value::as_str) { Some(pid) => state.store.get_context_proposal(pid).await.ok(), None => None };
    let diff_summary = approval.payload.get("diff_summary").and_then(Value::as_str).or_else(|| run_step.as_ref().and_then(|s| s.diff_summary.as_deref())).or_else(|| proposal_detail.as_ref().map(|p| p.diff_summary.as_str()));

    let step_id = format!("summarize-{}", short_id(approval_id));
    let synthetic_task = make_synthetic_task(step_id.clone(), &workspace.id, compact_readable_title(&approval.title, 36), IsolationMode::SharedLock, override_cfg, started_at);
    let binding = resolve_live_binding(state, &workspace.id, workspace_root, &synthetic_task, Some(&override_cfg.cloned().unwrap_or_default())).await;
    if use_mock || binding.provider == AgentProvider::Mock || binding.adapter.is_none() {
        let model_label = if use_mock { "local-summarizer".into() } else { binding.model.clone().unwrap_or_else(|| "local-fallback".into()) };
        let summary = parse_ai_summary_from_output("", &approval, lang, linked_task.as_ref(), diff_summary, if use_mock { "mock" } else { "local_fallback" }, &model_label, &Utc::now().to_rfc3339());
        let updated = state.store.update_approval_ai_summary(approval_id, serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?).await?;
        return Ok((updated, summary));
    }

    let handoff_text = approval.payload.get("handoff_summary").and_then(Value::as_str).or_else(|| run_step.as_ref().and_then(|s| s.handoff_summary.as_deref())).unwrap_or("");
    let lang_instruction = if lang.eq_ignore_ascii_case("en") { "Write all summary strings in concise, natural English." } else { "请使用简洁清晰的中文输出所有字段内容。" };
    let callback_note = if binding.transport == AgentTransport::AntigravityConversation {
        format!("\nIMPORTANT (Antigravity Conversation Mode): `ConversationService` only preserves a short text summary, so if you have local HTTP access, POST your JSON object to `http://127.0.0.1:{}/api/v1/approvals/{approval_id}/summary` (`Content-Type: application/json`), AND return the final JSON or concise conclusion in your final response.", state.http_port)
    } else { String::new() };
    let system_prompt = format!("You are reviewing a Lokiro Human-in-the-Loop approval item to give the Human Director a clear final conclusion.\n{lang_instruction}\nDo NOT modify repository files or run destructive commands.\n\nReturn STRICT JSON matching this schema:\n{{\"conclusion\": \"1-2 sentence final conclusion\", \"highlights\": [\"key change 1\", \"key change 2\"], \"verification\": \"test/build status\", \"risks\": [\"any missing check or risk\"], \"recommendation\": \"approve|continue|reject\", \"recommendation_reason\": \"why\"}}");

    let mut filtered_payload = approval.payload.clone();
    if let Some(obj) = filtered_payload.as_object_mut() { for k in ["handoff_summary", "diff_summary", "ai_summary"] { obj.remove(k); } }
    let raw_payload_section = if filtered_payload.is_null() || filtered_payload.as_object().is_some_and(|m| m.is_empty()) { String::new() }
        else { format!("\n\n## Raw Payload\n{}", truncate_chars(&serde_json::to_string_pretty(&filtered_payload).map_err(|e| LokiroError::Internal(e.to_string()))?, 2000)) };
    let handoff_section = if handoff_text.trim().is_empty() { String::new() } else { format!("\n\n## Handoff Summary\n{}", truncate_chars(handoff_text, 2500)) };
    let diff_section = diff_summary.map(str::trim).filter(|s| !s.is_empty()).map(|d| format!("\n\n## Diff Summary\n{}", truncate_chars(d, 2000))).unwrap_or_default();
    let prompt = format!("## Approval Metadata\nApproval ID: `{approval_id}`\nKind: `{:?}`\nTitle: {}\nTask: {}\nAgent: {}\n\n## Description\n{}{handoff_section}{diff_section}{raw_payload_section}{callback_note}", approval.kind, approval.title, linked_task.as_ref().map(|t| t.title.as_str()).unwrap_or("(none)"), approval.agent_id.as_deref().unwrap_or("(none)"), truncate_chars(&approval.description, 2500));

    let fallback_binding_model = binding.model.clone();
    let (outcome, eff_model, provider) = execute_synthetic_model_call(state, binding, SyntheticModelCall {
        workspace_id: &workspace.id, workspace_root, run_id: approval.run_id.as_deref(), task_id: approval.task_id.as_deref(), step_id: &step_id,
        agent_id: "approval-summarizer", phase: "approval_summary", cache_key: format!("lokiro:{}:approval-summary:{lang}", workspace.id), task: synthetic_task, prompt, system_prompt,
    }).await?;

    let latest = state.store.get_approval(approval_id).await?;
    if let Some(cb_val) = latest.payload.get("ai_summary") && let Ok(mut cb) = serde_json::from_value::<ApprovalAiSummary>(cb_val.clone())
        && chrono::DateTime::parse_from_rfc3339(&cb.generated_at).is_ok_and(|ts| ts.with_timezone(&Utc) >= started_at)
    {
        if cb.provider.is_empty() { cb.provider = provider.as_str().into(); }
        if cb.model.is_empty() { cb.model = fallback_binding_model.unwrap_or_else(|| provider.as_str().into()); }
        return Ok((latest, cb));
    }
    let summary = parse_ai_summary_from_output(&outcome.summary, &approval, lang, linked_task.as_ref(), diff_summary, provider.as_str(), &eff_model, &Utc::now().to_rfc3339());
    let updated = state.store.update_approval_ai_summary(approval_id, serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?).await?;
    Ok((updated, summary))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerateTaskTitleOutcome { pub title: String, pub description: String, pub generated_by: String, pub compacted: bool }

pub(super) fn merge_preserved_description(raw_text: &str, existing_desc: &str, final_title: &str) -> String {
    let (t_text, t_desc) = (raw_text.trim(), existing_desc.trim());
    if final_title.trim() == t_text { return t_desc.into(); }
    if t_desc.is_empty() { t_text.into() } else if t_desc.contains(t_text) { t_desc.into() } else { format!("{t_text}\n\n{t_desc}") }
}

fn parse_generated_title_from_model_text(raw_output: &str) -> Option<String> {
    let t = raw_output.trim();
    if t.is_empty() { return None; }
    let mut candidates = vec![t];
    if let Some(s) = t.find('{') && let Some(e) = t.rfind('}') && e > s { candidates.push(&t[s..=e]); }
    for json_str in candidates {
        if let Ok(val) = serde_json::from_str::<Value>(json_str) && let Some(title) = val.get("title").and_then(Value::as_str)
            && let Some(valid) = validate_generated_title_candidate(&compact_readable_title(title, 44))
        { return Some(valid); }
    }
    for line in t.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("```") || line.starts_with(['{', '}']) { continue; }
        let cleaned = ["Title:", "title:", "标题：", "标题:"].iter().find_map(|p| line.strip_prefix(p)).unwrap_or(line).trim();
        if let Some(valid) = validate_generated_title_candidate(&compact_readable_title(cleaned, 44)) { return Some(valid); }
    }
    None
}

fn make_title_outcome(trimmed_text: &str, trimmed_desc: &str, title: String, generated_by: String) -> GenerateTaskTitleOutcome {
    GenerateTaskTitleOutcome { compacted: title != trimmed_text, description: merge_preserved_description(trimmed_text, trimmed_desc, &title), title, generated_by }
}

/// Generates a concise, readable task title from a verbose user prompt or requirement text.
pub async fn generate_concise_task_title(
    state: &AppState, workspace_id: &str, raw_text: &str, description: Option<&str>, language: Option<&str>, override_cfg: Option<&OrchestratorModelOverride>, use_mock: bool,
) -> LokiroResult<GenerateTaskTitleOutcome> {
    let workspace = state.store.get_workspace(workspace_id).await?;
    let trimmed_text = raw_text.trim();
    if trimmed_text.is_empty() { return Err(LokiroError::Validation("text must not be empty".into())); }
    let (trimmed_desc, local_title) = (description.map(str::trim).unwrap_or(""), compact_readable_title(trimmed_text, 40));
    if use_mock { return Ok(make_title_outcome(trimmed_text, trimmed_desc, local_title, "local_compactor".into())); }

    let (workspace_root, synthetic_id) = (Path::new(&workspace.root_path), format!("gen-title-{}", short_id(&Uuid::new_v4().to_string())));
    let synthetic_task = make_synthetic_task(synthetic_id.clone(), &workspace.id, local_title.clone(), IsolationMode::ReadOnly, override_cfg, Utc::now());
    let mut effective_override = override_cfg.cloned().unwrap_or_default();
    if effective_override.model.is_none() && effective_override.effort.is_none() { effective_override.effort = Some(ReasoningEffort::Minimal); }
    let binding = resolve_live_binding(state, &workspace.id, workspace_root, &synthetic_task, Some(&effective_override)).await;
    if binding.provider == AgentProvider::Mock || binding.adapter.is_none() { return Ok(make_title_outcome(trimmed_text, trimmed_desc, local_title, "local_fallback".into())); }

    let lang_hint = match language.map(str::trim) {
        Some(l) if l.eq_ignore_ascii_case("en") => "Write the title in concise natural English (<= 48 chars).",
        Some(l) if l.eq_ignore_ascii_case("zh") => "请使用简洁自然的中文标题（不超过 18 个汉字）。",
        _ => "Match the language of the input text (Chinese <= 18 chars, English <= 48 chars).",
    };
    let system_prompt = format!("You distill verbose software engineering task requests into a single concise, scannable title.\n{lang_hint}\nRules:\n- Use a crisp verb-object phrase summarizing the core objective.\n- No prefixes (no '[ws]', no 'Lokiro:', no quotes, no numbering).\n- Do NOT modify any files or run any tools.\n- Reply with STRICT JSON only: {{\"title\": \"...\"}}");
    let prompt = if trimmed_desc.is_empty() { format!("Requirement:\n{}", truncate_chars(trimmed_text, 1500)) } else { format!("Requirement:\n{}\n\nAdditional Context:\n{}", truncate_chars(trimmed_text, 1200), truncate_chars(trimmed_desc, 1200)) };

    if let Ok((outcome, eff_model, provider)) = execute_synthetic_model_call(state, binding, SyntheticModelCall {
        workspace_id: &workspace.id, workspace_root, run_id: None, task_id: None, step_id: &synthetic_id,
        agent_id: "title-generator", phase: "title_generation", cache_key: format!("lokiro:{}:title-gen", workspace.id), task: synthetic_task, prompt, system_prompt,
    }).await {
        let parsed = outcome.raw_output.as_ref().and_then(|v| v.get("assistant_text")).and_then(Value::as_str).and_then(parse_generated_title_from_model_text)
            .or_else(|| parse_generated_title_from_model_text(&outcome.summary)).or_else(|| extract_generated_title_from_outcome(&outcome));
        if let Some(model_title) = parsed { return Ok(make_title_outcome(trimmed_text, trimmed_desc, model_title, format!("{}:{}", provider.as_str(), eff_model))); }
    }
    Ok(make_title_outcome(trimmed_text, trimmed_desc, local_title, "local_fallback".into()))
}
