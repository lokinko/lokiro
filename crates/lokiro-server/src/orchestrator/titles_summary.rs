use super::*;

pub(super) const OVERLY_LONG_TITLE_THRESHOLD_UNITS: usize = 44;

pub(super) fn title_char_display_width(ch: char) -> usize {
    match ch as u32 { 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE10..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x2FA1F => 2, _ => 1 }
}

pub(super) fn title_display_width(s: &str) -> usize { s.chars().map(title_char_display_width).sum() }

pub(super) fn strip_redundant_task_title_prefixes(raw: &str) -> String {
    let mut current = raw.trim().to_string();
    loop {
        let lower = current.to_ascii_lowercase();
        let next = if let Some(rest_after_open) = current.strip_prefix('[') && let Some(close_idx) = rest_after_open.find(']')
        {
            let tail = rest_after_open[close_idx + 1..].trim_start();
            let tail_lower = tail.to_ascii_lowercase();
            if tail_lower.starts_with("lokiro:")
                || tail_lower.starts_with("lokiro：")
                || tail_lower.starts_with("lokiro shared")
                || tail_lower.starts_with("summarize approval:")
            { Some(tail.to_string()) } else { None }
        } else if lower.starts_with("lokiro shared")
            && let Some(colon_idx) = current.find([':', '：'])
        {
            if colon_idx <= 48 {
                let delim_len = current[colon_idx..].chars().next().map(char::len_utf8).unwrap_or(1);
                Some(current[colon_idx + delim_len..].trim_start().to_string())
            } else { None }
        } else if lower.starts_with("lokiro:") {
            Some(current["lokiro:".len()..].trim_start().to_string())
        } else if lower.starts_with("lokiro：") {
            Some(current["lokiro：".len()..].trim_start().to_string())
        } else if lower.starts_with("summarize approval:") {
            Some(current["summarize approval:".len()..].trim_start().to_string())
        } else { None };

        match next { Some(stripped) if stripped != current => current = stripped, _ => break }
    }
    current
}

pub(super) fn strip_leading_list_marker(raw: &str) -> &str {
    let s = raw.trim_start();
    if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")).or_else(|| s.strip_prefix("• "))
    { return rest.trim_start(); }
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() { i += 1; }
    if i > 0 && i <= 3 && i < bytes.len() {
        let rest = &s[i..];
        if let Some(tail) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")).or_else(|| rest.strip_prefix("、"))
        { return tail.trim_start(); }
    }
    s
}

/// Returns `true` when a task title exceeds the concise readability threshold (`> 44` visual
/// width units where CJK/fullwidth = 2 and ASCII = 1) or contains multiline / multi-sentence
/// long prose that should be summarized.
pub fn is_overly_long_task_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() { return false; }
    if trimmed.lines().filter(|l| !l.trim().is_empty()).count() > 1 { return true; }
    let width = title_display_width(trimmed);
    if width > OVERLY_LONG_TITLE_THRESHOLD_UNITS { return true; }
    if width > 30 {
        for (idx, ch) in trimmed.char_indices() {
            let next = idx + ch.len_utf8();
            let is_sentence_break = matches!(ch, '。' | '！' | '？')
                || (matches!(ch, '.' | '!' | '?') && trimmed[next..].starts_with(char::is_whitespace));
            if is_sentence_break && !trimmed[next..].trim().is_empty() { return true; }
        }
    }
    false
}

/// Compacts a raw task title or requirement text to fit cleanly within `max_units` display width
/// units (CJK/fullwidth = 2, ASCII = 1), preferring sentence/punctuation/word boundaries.
pub fn compact_readable_title(raw: &str, max_units: usize) -> String {
    let max_units = max_units.max(8);
    let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let no_prefix = strip_redundant_task_title_prefixes(&collapsed);
    let cleaned = strip_leading_list_marker(&no_prefix).trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '「' | '」')).trim();
    if cleaned.is_empty() { return "Untitled Task".to_string(); }
    if title_display_width(cleaned) <= max_units { return cleaned.to_string(); }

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
        if units + w > max_units { break; }
        units += w;
        let next_idx = idx + ch.len_utf8();
        if units <= max_units.saturating_sub(1) { budget_end = next_idx; }
        if units >= min_sentence_units
            && (matches!(ch, '。' | '！' | '？' | '；' | ';')
                || (matches!(ch, '.' | '!' | '?') && cleaned[next_idx..].starts_with(char::is_whitespace)))
        { sentence_cut = Some(idx); } else if units >= min_pause_units
            && matches!(ch, '，' | '、' | ',' | '：' | ':' | '—' | '–')
        { pause_cut = Some(idx); } else if units >= min_sentence_units
            && ch.is_whitespace()
            && prev_char.is_some_and(|p| !p.is_whitespace())
        { word_cut = Some(idx); }
        prev_char = Some(ch);
    }

    fn trim_trailing_punct(s: &str) -> &str {
        s.trim().trim_end_matches(|c: char| { matches!(c, ',' | '.' | ';' | ':' | '-' | '—' | '–' | '，' | '。' | '；' | '：' | '、') }).trim()
    }

    if let Some(cut) = sentence_cut.or(pause_cut) {
        let candidate = trim_trailing_punct(&cleaned[..cut]);
        if !candidate.is_empty() { return candidate.to_string(); }
    }

    let mut slice = &cleaned[..budget_end];
    if let Some(next_ch) = cleaned[budget_end..].chars().next()
        && next_ch.is_ascii_alphanumeric()
        && let Some(wc) = word_cut
        && wc <= budget_end
    { slice = &cleaned[..wc]; }
    let trimmed = trim_trailing_punct(slice);
    if trimmed.is_empty() { "Untitled Task".to_string() } else { format!("{trimmed}…") }
}

pub(super) fn validate_generated_title_candidate(candidate: &str) -> Option<String> {
    let raw = candidate.trim();
    if raw.is_empty() || raw.contains('\n') || raw.contains('\r') { return None; }
    let cleaned = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '「' | '」')).trim();
    let width = title_display_width(cleaned);
    if !(4..=56).contains(&width) { return None; }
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
    { return None; }
    Some(cleaned.to_string())
}

pub(super) fn extract_generated_title_from_raw_output(raw: &Value) -> Option<String> {
    for candidate in [
        raw.get("generated_title").and_then(Value::as_str), raw.get("conversation").and_then(|c| c.get("title")).and_then(Value::as_str), raw.get("conversation").and_then(|c| c.get("state")).and_then(|s| s.get("title")).and_then(Value::as_str),
        raw.get("conversation").and_then(|c| c.get("state")).and_then(|s| s.get("summary")).and_then(Value::as_str),
    ] {
        if let Some(valid) = candidate.and_then(validate_generated_title_candidate) { return Some(valid); }
    }
    None
}

pub(super) fn extract_generated_title_from_outcome(outcome: &lokiro_runtime::ExecutionOutcome) -> Option<String> { outcome.raw_output.as_ref().and_then(extract_generated_title_from_raw_output) }

pub(super) fn extract_generated_title_from_conversation(payload: &Value) -> Option<String> {
    let conv = payload.get("conversation").unwrap_or(payload);
    for candidate in [
        conv.get("title").and_then(Value::as_str), conv.get("state").and_then(|s| s.get("title")).and_then(Value::as_str), conv.get("state").and_then(|s| s.get("summary")).and_then(Value::as_str),
    ] {
        if let Some(valid) = candidate.and_then(validate_generated_title_candidate) { return Some(valid); }
    }
    None
}

/// Non-destructively records a valid native generated conversation title on a task node, and
/// replaces `task.title` only when the current title is overly long, has not been manually edited,
/// and has not already been auto-compacted. Original text is preserved in `metadata.original_title`
/// (and copied into `task.description` if empty).
pub(super) async fn maybe_sync_generated_task_title(store: &lokiro_store::Store, task_id: &str, candidate: &str, source: &str) -> bool {
    let Some(clean_title) = validate_generated_title_candidate(candidate) else { return false; };
    let Ok(task) = store.get_task(task_id).await else { return false; };
    let mut map = match task.metadata { Value::Object(m) => m, _ => serde_json::Map::new() };
    let prev_generated = map.get("conversation_generated_title").and_then(Value::as_str).map(ToString::to_string);
    let manually_edited = map.get("title_manually_edited").and_then(Value::as_bool).unwrap_or(false);
    let already_compacted = map.get("title_auto_compacted").and_then(Value::as_bool).unwrap_or(false);
    let prev_source = map.get("conversation_generated_title_source").and_then(Value::as_str).unwrap_or("");
    let is_authoritative_source = matches!(source, "conversation_completed" | "shared_conversation_completed" | "execution_outcome" | "shared_execution_outcome" | "decompose_outcome");
    let can_upgrade_provisional = already_compacted
        && !manually_edited
        && is_authoritative_source
        && matches!(prev_source, "conversation_state" | "shared_conversation_state");
    let should_replace_title = !manually_edited
        && task.title.trim() != clean_title
        && ((!already_compacted && is_overly_long_task_title(&task.title)) || can_upgrade_provisional);

    if prev_generated.as_deref() == Some(clean_title.as_str()) && !should_replace_title { return false; }

    map.insert("conversation_generated_title".to_string(), json!(clean_title));
    map.insert("conversation_generated_title_source".to_string(), json!(source));

    let (next_title, next_description) = if should_replace_title {
        map.entry("original_title".to_string()).or_insert_with(|| json!(task.title));
        map.insert("title_auto_compacted".to_string(), json!(true));
        let desc = if task.description.trim().is_empty() { Some(task.title.clone()) } else { None };
        (Some(clean_title), desc)
    } else { (None, None) };

    store.update_task(task_id, TaskUpdatePatch { title: next_title, description: next_description, metadata: Some(Value::Object(map)), expected_version: None, ..Default::default() }).await.is_ok()
}

/// Structured AI conclusion summary stored in `approvals.payload_json["ai_summary"]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalAiSummary {
    pub conclusion: String,
    #[serde(default)] pub highlights: Vec<String>,
    #[serde(default)] pub verification: String,
    #[serde(default)] pub risks: Vec<String>,
    pub recommendation: String,
    #[serde(default)] pub recommendation_reason: String,
    #[serde(default)] pub provider: String,
    #[serde(default)] pub model: String,
    pub generated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SubmitApprovalSummaryInput {
    pub conclusion: String,
    #[serde(default)] pub highlights: Vec<String>,
    #[serde(default)] pub verification: Option<String>,
    #[serde(default)] pub risks: Vec<String>,
    #[serde(default)] pub recommendation: Option<String>,
    #[serde(default)] pub recommendation_reason: Option<String>,
    #[serde(default)] pub provider: Option<String>,
    #[serde(default)] pub model: Option<String>,
}

pub(super) fn normalize_recommendation(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("approve" | "approved" | "accept") => "approve".to_string(), Some("reject" | "rejected" | "decline") => "reject".to_string(),
        Some("continue" | "supplement" | "revise" | "request_changes") => "continue".to_string(), _ => "approve".to_string(),
    }
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars { return trimmed.to_string(); }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

pub(super) fn extract_json_object_str(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') { return Some(trimmed); }
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            let inner = rest[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') { return Some(inner); }
        }
    }
    let start = trimmed.find('{')?; let end = trimmed.rfind('}')?;
    (end > start).then_some(&trimmed[start..=end])
}

pub(super) fn extract_fallback_fields(
    approval: &ApprovalRequest, language: &str, linked_task: Option<&TaskNode>, diff_summary: Option<&str>,
) -> (String, Vec<String>, String, Vec<String>, String, String) {
    let is_en = language.eq_ignore_ascii_case("en");
    let raw_handoff = approval.payload.get("handoff_summary").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).or_else(|| {
            let d = approval.description.trim();
            (!d.is_empty()).then_some(d)
        }).unwrap_or(approval.title.as_str());

    let conclusion = truncate_chars(raw_handoff.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(approval.title.as_str()), 220);

    let mut highlights = Vec::new();
    for line in raw_handoff.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
        if cleaned.len() >= 12 && highlights.len() < 4 && !highlights.iter().any(|h| h == cleaned) { highlights.push(truncate_chars(cleaned, 140)); }
    }
    if highlights.is_empty()
        && let Some(t) = linked_task
    { highlights.push(if is_en { format!("Task: {}", t.title) } else { format!("关联任务：{}", t.title) }); }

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
    }) { truncate_chars(line, 180) } else if let Some(diff) = diff_summary.map(str::trim).filter(|s| !s.is_empty()) {
        let line_count = diff.lines().count();
        if is_en {
            format!("Diff captured ({line_count} lines); no explicit test output detected.")
        } else { format!("已捕获代码变更（{line_count} 行）；正文未包含显式测试结果。") }
    } else if is_en { "No explicit test or verification log mentioned.".to_string() } else { "未在交付文本中检测到明确的测试/构建验证记录。".to_string() };

    let mut risks = Vec::new();
    let trimmed_handoff = raw_handoff.trim();
    let has_diff = diff_summary.map(str::trim).is_some_and(|s| !s.is_empty());
    let handoff_chars = trimmed_handoff.chars().count();
    let looks_like_echo = trimmed_handoff.starts_with("You are executing Lokiro workflow task")
        || trimmed_handoff.starts_with("Lokiro Workspace `");
    let looks_too_sparse = !has_diff && handoff_chars < 6;
    if looks_like_echo {
        risks.push(if is_en { "Agent handoff summary appears to echo the task prompt." } else { "交付内容疑似回显任务提示词，建议确认实际产出。" }.to_string());
    } else if looks_too_sparse {
        risks.push(if is_en { "Agent handoff summary is very sparse with no captured diff." } else { "交付摘要过短且未捕获代码变更，建议确认实际产出。" }.to_string());
    }
    if lower_all.contains("fail") || lower_all.contains("error") || lower_all.contains("panic") {
        risks.push(if is_en { "Failure or error keywords detected in payload." } else { "交付文本中出现失败/错误关键词，请重点核对。" }.to_string());
    }

    let (recommendation, reason) = if looks_like_echo || looks_too_sparse || !risks.is_empty() {
        ("continue".to_string(), if is_en { "Recommend reviewing details or requesting a supplemental pass before final approval." } else { "建议补充具体验收/修改要求后继续推进，或核对原始详情。" }.to_string())
    } else { ( "approve".to_string(), if is_en { "Deliverable summary is clear with no obvious blockers." } else { "交付结论清晰且未发现明显阻塞风险，可确认批准。" }.to_string(), ) };

    (conclusion, highlights, verification, risks, recommendation, reason)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn parse_ai_summary_from_output(
    raw_output: &str, approval: &ApprovalRequest, language: &str, linked_task: Option<&TaskNode>, diff_summary: Option<&str>, provider: &str, model: &str, now_str: &str,
) -> ApprovalAiSummary {
    let (fb_conc, fb_high, fb_ver, fb_risk, fb_rec, fb_reason) =
        extract_fallback_fields(approval, language, linked_task, diff_summary);

    if let Some(json_slice) = extract_json_object_str(raw_output)
        && let Ok(v) = serde_json::from_str::<Value>(json_slice)
        && let Some(conc) = v.get("conclusion").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    {
        let highlights = v.get("highlights").and_then(Value::as_array).map(|arr| {
                arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).collect::<Vec<_>>()
            }).filter(|v| !v.is_empty()).unwrap_or(fb_high);
        let verification = v.get("verification").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).unwrap_or(fb_ver);
        let risks = v.get("risks").and_then(Value::as_array).map(|arr| { arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).collect::<Vec<_>>() }).unwrap_or(fb_risk);
        let recommendation = normalize_recommendation(v.get("recommendation").and_then(Value::as_str));
        let recommendation_reason = v.get("recommendation_reason").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).unwrap_or(fb_reason);
        return ApprovalAiSummary { conclusion: conc.to_string(), highlights, verification, risks, recommendation, recommendation_reason, provider: provider.to_string(), model: model.to_string(), generated_at: now_str.to_string() };
    }

    let trimmed = raw_output.trim();
    let is_generic_conv_msg = trimmed.is_empty()
        || trimmed.starts_with("Antigravity conversation ")
        || trimmed.starts_with("You are summarizing ");
    ApprovalAiSummary {
        conclusion: if is_generic_conv_msg { fb_conc } else { truncate_chars(trimmed, 420) }, highlights: fb_high, verification: fb_ver, risks: fb_risk,
        recommendation: fb_rec, recommendation_reason: fb_reason, provider: provider.to_string(), model: model.to_string(), generated_at: now_str.to_string(),
    }
}

/// Persists an externally submitted structured summary (e.g., from Antigravity conversation callback).
pub async fn submit_approval_summary(state: &AppState, approval_id: &str, input: SubmitApprovalSummaryInput) -> LokiroResult<(ApprovalRequest, ApprovalAiSummary)> {
    let conclusion = input.conclusion.trim();
    if conclusion.is_empty() { return Err(LokiroError::Validation("summary conclusion cannot be empty".to_string())); }
    let summary = ApprovalAiSummary {
        conclusion: conclusion.to_string(), highlights: input.highlights.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        verification: input.verification.unwrap_or_default().trim().to_string(), risks: input.risks.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        recommendation: normalize_recommendation(input.recommendation.as_deref()), recommendation_reason: input.recommendation_reason.unwrap_or_default().trim().to_string(),
        provider: input.provider.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "antigravity".to_string()),
        model: input.model.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| DEFAULT_ANTIGRAVITY_MODEL.to_string()), generated_at: Utc::now().to_rfc3339(),
    };
    let updated = state.store.update_approval_ai_summary(approval_id, serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?).await?;
    Ok((updated, summary))
}

/// Summarizes an approval item using the selected/configured model (or fast local fallback when
/// running in mock/offline mode) and caches the result on `approvals.payload["ai_summary"]`.
pub async fn summarize_approval_with_model(
    state: &AppState, approval_id: &str, override_cfg: Option<&OrchestratorModelOverride>, language: Option<&str>, use_mock: bool,
) -> LokiroResult<(ApprovalRequest, ApprovalAiSummary)> {
    let started_at = Utc::now();
    let approval = state.store.get_approval(approval_id).await?;
    let workspace = state.store.get_workspace(&approval.workspace_id).await?;
    let workspace_root = Path::new(&workspace.root_path);
    let lang = language.unwrap_or("zh");

    let linked_task = if let Some(ref tid) = approval.task_id { state.store.get_task(tid).await.ok() } else { None };

    let run_step = if let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id) {
        state.store.list_run_steps(rid).await.ok().and_then(|steps| steps.into_iter().find(|s| s.task_id == *tid))
    } else { None };

    let proposal_detail = if let Some(pid) = approval.payload.get("proposal_id").and_then(Value::as_str) {
        state.store.get_context_proposal(pid).await.ok()
    } else { None };

    let diff_summary = approval.payload.get("diff_summary").and_then(Value::as_str).or_else(|| run_step.as_ref().and_then(|s| s.diff_summary.as_deref())).or_else(|| proposal_detail.as_ref().map(|p| p.diff_summary.as_str()));

    let synthetic_task = TaskNode {
        id: format!("summarize-{}", short_id(approval_id)), workspace_id: workspace.id.clone(), title: compact_readable_title(&approval.title, 36), description: String::new(),
        status: TaskStatus::Ready, priority: 0, isolation_mode: IsolationMode::SharedLock, approval_policy: ApprovalPolicy::None, discovery_policy: Default::default(),
        write_scope: Vec::new(), read_scope: Vec::new(), context_doc_ids: Vec::new(), assigned_agent_id: None, preferred_provider: override_cfg.and_then(|o| o.provider),
        created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(), parent_task_id: None, kanban_column: "ready".to_string(), position_x: 0.0,
        position_y: 0.0, version: 1, metadata: Value::Object(Default::default()), created_at: started_at, updated_at: started_at,
    };

    let effective_override = override_cfg.cloned().unwrap_or_default();

    let binding = resolve_live_binding(state, &workspace.id, workspace_root, &synthetic_task, Some(&effective_override)).await;

    let now_str = Utc::now().to_rfc3339();
    if use_mock || binding.provider == AgentProvider::Mock || binding.adapter.is_none() {
        let model_label = if use_mock { "local-summarizer".to_string() } else { binding.model.clone().unwrap_or_else(|| "local-fallback".to_string()) };
        let summary = parse_ai_summary_from_output("", &approval, lang, linked_task.as_ref(), diff_summary, if use_mock { "mock" } else { "local_fallback" }, &model_label, &now_str);
        let updated = state.store.update_approval_ai_summary(approval_id, serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?).await?;
        return Ok((updated, summary));
    }

    let Some(adapter) = binding.adapter else { unreachable!("checked above") };

    let handoff_text = approval.payload.get("handoff_summary").and_then(Value::as_str).or_else(|| run_step.as_ref().and_then(|s| s.handoff_summary.as_deref())).unwrap_or("");

    let lang_instruction = if lang.eq_ignore_ascii_case("en") {
        "Write all summary strings in concise, natural English."
    } else { "请使用简洁清晰的中文输出所有字段内容。" };
    let callback_note = if binding.transport == AgentTransport::AntigravityConversation {
        format!(
            "\nIMPORTANT (Antigravity Conversation Mode): `ConversationService` only preserves a short text summary, so if you have local HTTP access, POST your JSON object to `http://127.0.0.1:{}/api/v1/approvals/{approval_id}/summary` (`Content-Type: application/json`), AND return the final JSON or concise conclusion in your final response.",
            state.http_port
        )
    } else { String::new() };

    let static_system_prompt = format!(
        "You are reviewing a Lokiro Human-in-the-Loop approval item to give the Human Director a clear final conclusion.\n\
         {lang_instruction}\n\
         Do NOT modify repository files or run destructive commands.\n\n\
         Return STRICT JSON matching this schema:\n\
         {{\"conclusion\": \"1-2 sentence final conclusion\", \"highlights\": [\"key change 1\", \"key change 2\"], \"verification\": \"test/build status\", \"risks\": [\"any missing check or risk\"], \"recommendation\": \"approve|continue|reject\", \"recommendation_reason\": \"why\"}}"
    );

    let mut filtered_payload = approval.payload.clone();
    if let Some(obj) = filtered_payload.as_object_mut() { obj.remove("handoff_summary"); obj.remove("diff_summary"); obj.remove("ai_summary"); }
    let raw_payload_section = if filtered_payload.is_null()
        || filtered_payload.as_object().is_some_and(|m| m.is_empty())
    { String::new() } else {
        let pretty = serde_json::to_string_pretty(&filtered_payload).map_err(|e| LokiroError::Internal(e.to_string()))?;
        format!("\n\n## Raw Payload\n{}", truncate_chars(&pretty, 2000))
    };

    let handoff_section = if handoff_text.trim().is_empty() { String::new() } else { format!("\n\n## Handoff Summary\n{}", truncate_chars(handoff_text, 2500)) };
    let diff_section = match diff_summary.map(str::trim).filter(|s| !s.is_empty()) { Some(diff) => format!("\n\n## Diff Summary\n{}", truncate_chars(diff, 2000)), None => String::new() };

    let prompt = format!(
        "## Approval Metadata\n\
         Approval ID: `{approval_id}`\n\
         Kind: `{:?}`\n\
         Title: {title}\n\
         Task: {task_title}\n\
         Agent: {agent_id}\n\n\
         ## Description\n\
         {desc}{handoff_section}{diff_section}{raw_payload_section}{callback_note}",
        approval.kind, title = approval.title, task_title = linked_task.as_ref().map(|t| t.title.as_str()).unwrap_or("(none)"), agent_id = approval.agent_id.as_deref().unwrap_or("(none)"), desc = truncate_chars(&approval.description, 2500),
    );

    let (events_tx, _events_rx) = mpsc::channel(32);
    let step_id = format!("summarize-{}", short_id(approval_id));
    let model_hint = binding.model.clone();
    let mut summarize_meta = Value::Object(Default::default());
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut summarize_meta, &workspace.id, workspace_root).await;
    let prompt_for_usage = format!("{static_system_prompt}\n\n{prompt}");
    let ctx = ExecutionContext {
        workspace_id: workspace.id.clone(), run_id: approval.run_id.clone(), step_id: step_id.clone(), agent_id: "approval-summarizer".to_string(), task: synthetic_task,
        workspace_root: resolved_ws_root.clone(), working_dir: resolved_ws_root, mcp_server_url: None, prompt: prompt.clone(), system_prompt: Some(static_system_prompt),
        session_continuation: None, cache_key: Some(format!("lokiro:{}:approval-summary:{lang}", workspace.id)), conversation_history: Vec::new(), model: binding.model.clone(), effort: binding.effort, approval_handler: None, metadata: summarize_meta,
    };

    let outcome = adapter.execute(ctx, events_tx).await?;
    record_antigravity_project_outcome(state, &workspace.id, approval.run_id.as_deref(), approval.task_id.as_deref(), Some("approval-summarizer"), "approval_summary", &outcome).await;
    record_step_usage(
        state, &workspace.id, approval.run_id.as_deref(), approval.task_id.as_deref(), Some(&step_id), Some("approval-summarizer"), binding.provider, binding.transport, model_hint.as_deref(), "approval_summary", &prompt_for_usage, &outcome,
    ).await;

    // Check if live Antigravity agent already POSTed structured summary via /summary callback.
    let latest_approval = state.store.get_approval(approval_id).await?;
    if let Some(cb_val) = latest_approval.payload.get("ai_summary")
        && let Ok(mut cb_summary) = serde_json::from_value::<ApprovalAiSummary>(cb_val.clone())
        && let Ok(cb_ts) = chrono::DateTime::parse_from_rfc3339(&cb_summary.generated_at)
        && cb_ts.with_timezone(&Utc) >= started_at
    {
        if cb_summary.provider.is_empty() { cb_summary.provider = binding.provider.as_str().to_string(); }
        if cb_summary.model.is_empty() { cb_summary.model = binding.model.clone().unwrap_or_else(|| binding.provider.as_str().to_string()); }
        return Ok((latest_approval, cb_summary));
    }

    let eff_model = outcome.raw_output.as_ref().and_then(|v| {
            v.get("effective_model").or_else(|| v.get("resolved_model")).and_then(Value::as_str)
        }).map(ToString::to_string).or(binding.model).unwrap_or_else(|| binding.provider.as_str().to_string());

    let summary = parse_ai_summary_from_output(&outcome.summary, &approval, lang, linked_task.as_ref(), diff_summary, binding.provider.as_str(), &eff_model, &Utc::now().to_rfc3339());

    let updated = state.store.update_approval_ai_summary(approval_id, serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?).await?;
    Ok((updated, summary))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerateTaskTitleOutcome { pub title: String, pub description: String, pub generated_by: String, pub compacted: bool }

pub(super) fn merge_preserved_description(raw_text: &str, existing_desc: &str, final_title: &str) -> String {
    let trimmed_text = raw_text.trim();
    let trimmed_desc = existing_desc.trim();
    if final_title.trim() == trimmed_text { return trimmed_desc.to_string(); }
    if trimmed_desc.is_empty() { trimmed_text.to_string() } else if trimmed_desc.contains(trimmed_text) { trimmed_desc.to_string() } else { format!("{trimmed_text}\n\n{trimmed_desc}") }
}

pub(super) fn parse_generated_title_from_model_text(raw_output: &str) -> Option<String> {
    let trimmed = raw_output.trim();
    if trimmed.is_empty() { return None; }
    // 1. Try JSON object extraction (`{"title": "..."}`), optionally inside markdown code fences.
    let mut candidates_to_parse = vec![trimmed.to_string()];
    if let Some(start) = trimmed.find('{') && let Some(end) = trimmed.rfind('}')
        && end > start
    { candidates_to_parse.push(trimmed[start..=end].to_string()); }
    for json_str in candidates_to_parse {
        if let Ok(val) = serde_json::from_str::<Value>(&json_str)
            && let Some(t) = val.get("title").and_then(Value::as_str)
        { let compact = compact_readable_title(t, 44); if let Some(valid) = validate_generated_title_candidate(&compact) { return Some(valid); } }
    }
    // 2. Fallback to first non-empty non-fence line.
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with("```") || l.starts_with('{') || l.starts_with('}') { continue; }
        let cleaned = l.strip_prefix("Title:").or_else(|| l.strip_prefix("title:")).or_else(|| l.strip_prefix("标题：")).or_else(|| l.strip_prefix("标题:")).unwrap_or(l).trim();
        let compact = compact_readable_title(cleaned, 44);
        if let Some(valid) = validate_generated_title_candidate(&compact) { return Some(valid); }
    }
    None
}

/// Generates a concise, readable task title from a verbose user prompt or requirement text,
/// reusing the workspace's live model binding pipeline (preferring lightweight models) with an
/// instant deterministic local compaction fallback in mock/offline environments.
pub async fn generate_concise_task_title(
    state: &AppState, workspace_id: &str, raw_text: &str, description: Option<&str>, language: Option<&str>, override_cfg: Option<&OrchestratorModelOverride>, use_mock: bool,
) -> LokiroResult<GenerateTaskTitleOutcome> {
    let workspace = state.store.get_workspace(workspace_id).await?;
    let trimmed_text = raw_text.trim();
    if trimmed_text.is_empty() { return Err(LokiroError::Validation("text must not be empty".into())); }
    let trimmed_desc = description.map(str::trim).unwrap_or("");
    let local_title = compact_readable_title(trimmed_text, 40);

    if use_mock {
        let merged_desc = merge_preserved_description(trimmed_text, trimmed_desc, &local_title);
        return Ok(GenerateTaskTitleOutcome { compacted: local_title != trimmed_text, title: local_title, description: merged_desc, generated_by: "local_compactor".to_string() });
    }

    let workspace_root = Path::new(&workspace.root_path);
    let started_at = Utc::now();
    let synthetic_id = format!("gen-title-{}", short_id(&Uuid::new_v4().to_string()));
    let synthetic_task = TaskNode {
        id: synthetic_id.clone(), workspace_id: workspace.id.clone(), title: local_title.clone(), description: String::new(), status: TaskStatus::Ready, priority: 0,
        isolation_mode: IsolationMode::ReadOnly, approval_policy: ApprovalPolicy::None, discovery_policy: Default::default(), write_scope: Vec::new(), read_scope: Vec::new(),
        context_doc_ids: Vec::new(), assigned_agent_id: None, preferred_provider: override_cfg.and_then(|o| o.provider), created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(), parent_task_id: None, kanban_column: "ready".to_string(), position_x: 0.0, position_y: 0.0, version: 1, metadata: Value::Object(Default::default()), created_at: started_at, updated_at: started_at,
    };

    let mut effective_override = override_cfg.cloned().unwrap_or_default();
    if effective_override.model.is_none() && effective_override.effort.is_none() { effective_override.effort = Some(ReasoningEffort::Minimal); }

    let binding = resolve_live_binding(state, &workspace.id, workspace_root, &synthetic_task, Some(&effective_override)).await;

    if binding.provider == AgentProvider::Mock || binding.adapter.is_none() {
        let merged_desc = merge_preserved_description(trimmed_text, trimmed_desc, &local_title);
        return Ok(GenerateTaskTitleOutcome { compacted: local_title != trimmed_text, title: local_title, description: merged_desc, generated_by: "local_fallback".to_string() });
    }

    let Some(adapter) = binding.adapter else { unreachable!("checked above"); };

    let lang_hint = match language.map(str::trim) {
        Some(l) if l.eq_ignore_ascii_case("en") => "Write the title in concise natural English (<= 48 chars).",
        Some(l) if l.eq_ignore_ascii_case("zh") => "请使用简洁自然的中文标题（不超过 18 个汉字）。", _ => "Match the language of the input text (Chinese <= 18 chars, English <= 48 chars).",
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
    } else { format!("Requirement:\n{}\n\nAdditional Context:\n{}", truncate_chars(trimmed_text, 1200), truncate_chars(trimmed_desc, 1200)) };

    let (events_tx, _events_rx) = mpsc::channel(16);
    let model_hint = binding.model.clone();
    let mut title_meta = Value::Object(Default::default());
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut title_meta, &workspace.id, workspace_root).await;
    let prompt_for_usage = format!("{system_prompt}\n\n{prompt}");
    let ctx = ExecutionContext {
        workspace_id: workspace.id.clone(), run_id: None, step_id: synthetic_id.clone(), agent_id: "title-generator".to_string(), task: synthetic_task,
        workspace_root: resolved_ws_root.clone(), working_dir: resolved_ws_root, mcp_server_url: None, prompt, system_prompt: Some(system_prompt), session_continuation: None,
        cache_key: Some(format!("lokiro:{}:title-gen", workspace.id)), conversation_history: Vec::new(), model: binding.model.clone(), effort: binding.effort, approval_handler: None, metadata: title_meta,
    };

    match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => {
            record_antigravity_project_outcome(state, &workspace.id, None, None, Some("title-generator"), "title_generation", &outcome).await;
            let eff_model = outcome.raw_output.as_ref().and_then(|v| {
                    v.get("effective_model").or_else(|| v.get("resolved_model")).and_then(Value::as_str)
                }).map(ToString::to_string).or(model_hint).unwrap_or_else(|| binding.provider.as_str().to_string());
            record_step_usage(state, &workspace.id, None, None, Some(&synthetic_id), Some("title-generator"), binding.provider, binding.transport, Some(&eff_model), "title_generation", &prompt_for_usage, &outcome).await;

            let assistant_text = outcome.raw_output.as_ref().and_then(|v| v.get("assistant_text")).and_then(Value::as_str);

            let parsed_title = assistant_text.and_then(parse_generated_title_from_model_text).or_else(|| parse_generated_title_from_model_text(&outcome.summary)).or_else(|| extract_generated_title_from_outcome(&outcome));

            if let Some(model_title) = parsed_title {
                let merged_desc =
                    merge_preserved_description(trimmed_text, trimmed_desc, &model_title);
                Ok(GenerateTaskTitleOutcome { compacted: model_title != trimmed_text, title: model_title, description: merged_desc, generated_by: format!("{}:{}", binding.provider.as_str(), eff_model) })
            } else {
                let merged_desc =
                    merge_preserved_description(trimmed_text, trimmed_desc, &local_title);
                Ok(GenerateTaskTitleOutcome { compacted: local_title != trimmed_text, title: local_title, description: merged_desc, generated_by: "local_fallback".to_string() })
            }
        }
        Err(_) => {
            let merged_desc = merge_preserved_description(trimmed_text, trimmed_desc, &local_title);
            Ok(GenerateTaskTitleOutcome { compacted: local_title != trimmed_text, title: local_title, description: merged_desc, generated_by: "local_fallback".to_string() })
        }
    }
}
