use super::*;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(super) struct PersistedSharedSessionV2 {
    #[serde(default = "default_session_schema_version")] pub(super) version: u32,
    #[serde(default)] pub(super) frozen_system_prompt: Option<String>,
    #[serde(default)] pub(super) prefix_sha256: Option<String>,
    #[serde(default)] pub(super) seen_doc_versions: BTreeMap<String, i64>,
    #[serde(default)] pub(super) seen_message_ids: Vec<String>,
    #[serde(default)] pub(super) seen_handoff_fingerprints: BTreeMap<String, String>,
    #[serde(default)] pub(super) seen_supplement_count: usize,
    #[serde(default)] pub(super) seen_task_ids: Vec<String>,
    #[serde(default)] pub(super) turns: Vec<ConversationTurn>,
}

pub(super) const fn default_session_schema_version() -> u32 { 2 }

pub(super) async fn load_shared_session(store: &lokiro_store::Store, scope_key: &str, parent_task_id: &str) -> Option<SharedConversationSession> {
    let rec = store.get_shared_session(scope_key, parent_task_id).await.ok().flatten()?;
    if rec.turns_json.is_object() {
        let v2 = serde_json::from_value::<PersistedSharedSessionV2>(rec.turns_json).unwrap_or_default();
        return Some(SharedConversationSession {
            conversation_id: rec.conversation_id, provider: rec.provider, transport: rec.transport, model: rec.model, turns: v2.turns,
            frozen_system_prompt: v2.frozen_system_prompt, prefix_sha256: v2.prefix_sha256, seen_doc_versions: v2.seen_doc_versions, seen_message_ids: v2.seen_message_ids,
            seen_handoff_fingerprints: v2.seen_handoff_fingerprints, seen_supplement_count: v2.seen_supplement_count, seen_task_ids: v2.seen_task_ids,
        });
    }
    let turns = serde_json::from_value::<Vec<ConversationTurn>>(rec.turns_json).unwrap_or_default();
    Some(SharedConversationSession {
        conversation_id: rec.conversation_id, provider: rec.provider, transport: rec.transport, model: rec.model, turns, frozen_system_prompt: None, prefix_sha256: None,
        seen_doc_versions: BTreeMap::new(), seen_message_ids: Vec::new(), seen_handoff_fingerprints: BTreeMap::new(), seen_supplement_count: 0, seen_task_ids: Vec::new(),
    })
}

/// Default number of most-recent turns preserved verbatim during shared session compaction.
pub const DEFAULT_SHARED_SESSION_RECENT_TURNS: usize = 6;

/// Default total token ceiling enforced on persisted `SharedConversationSession.turns`.
pub const DEFAULT_SHARED_SESSION_MAX_TOKENS: usize = 4_096;

/// Maximum tokens kept for the auto-cached Workspace Architecture & Hot-File Map.
pub const WORKSPACE_ARCH_MAP_MAX_TOKENS: usize = 1_050;

/// Derives a deterministic `<= 64`-character KV-cache routing key (`lokiro:<ws8>:<prefix16>`)
/// from `(workspace_id, sha256(system_prefix))`.
pub fn derive_prefix_cache_key(workspace_id: &str, system_prefix: &str) -> String {
    let ws8: String = workspace_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(8).collect();
    let ws_tag = if ws8.is_empty() { "ws" } else { ws8.as_str() };
    let hex = sha256_hex(format!("{workspace_id}\n{system_prefix}").as_bytes());
    let prefix16 = &hex[..16];
    format!("lokiro:{ws_tag}:{prefix16}")
}

pub(super) fn is_echo_boilerplate_line(lower: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "lokiro workspace ", "you are executing lokiro", "you are performing top-down planning", "you are collaborating inside lokiro", "workflow execution order:",
        "lokiro mcp server url:", "mcp server url:", "working directory:", "required handoff call:", "inherited parent understanding: lokiro workspace",
        "- inherited parent understanding: lokiro workspace", "inherited parent understanding: you are executing lokiro", "- inherited parent understanding: you are executing lokiro",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

pub(super) fn is_echo_boilerplate_heading(lower: &str) -> bool {
    const HEADINGS: &[&str] = &[
        "## master context", "## inherited ancestor", "## shared sibling plan", "## shared sibling execution batch", "## shared batch instructions",
        "## workspace architecture", "## task", "## task-scoped context", "## instructions", "## upstream handoffs", "## recent visible channel messages", "### sibling subtask",
    ];
    HEADINGS.iter().any(|h| lower.starts_with(h))
}

/// Filters echoed Lokiro prompt headers/sections from summaries and bounds output to `max_tokens`.
pub fn sanitize_context_summary(raw: &str, max_tokens: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || max_tokens == 0 { return String::new(); }
    let mut kept: Vec<&str> = Vec::new();
    let mut skipping_section = false;
    let mut prev_blank = false;

    for line in trimmed.lines() {
        let t = line.trim();
        let lower = t.to_ascii_lowercase();
        if t.is_empty() { if !skipping_section && !kept.is_empty() && !prev_blank { kept.push(""); prev_blank = true; } continue; }
        if is_echo_boilerplate_line(&lower) { continue; }
        if is_echo_boilerplate_heading(&lower) { skipping_section = true; continue; }
        if skipping_section { if t.starts_with("## ") { skipping_section = false; } else { continue; } }
        kept.push(t);
        prev_blank = false;
    }

    while kept.last().is_some_and(|l| l.is_empty()) { kept.pop(); }
    let cleaned = kept.join("\n");
    if cleaned.trim().is_empty() { return String::new(); }
    truncate_to_token_budget(cleaned.trim(), max_tokens)
}

/// Cleans a Planner `decomposition_summary`, falling back to a compact structured overview
/// of created subtasks when the runtime summary only echoed the initial Lokiro prompt.
pub fn sanitize_decomposition_summary(raw_summary: &str, parent_title: &str, created_tasks: &[TaskNode]) -> String {
    let cleaned = sanitize_context_summary(raw_summary, 256);
    if !cleaned.is_empty() { return cleaned; }
    if created_tasks.is_empty() { return String::new(); }
    let items: Vec<String> = created_tasks.iter().map(|t| {
            let scope = if t.write_scope.is_empty() { "unrestricted".to_string() } else { t.write_scope.join(", ") };
            format!("{} [{}]", t.title, scope)
        }).collect();
    let fallback = format!("Decomposed '{}' into {} subtask(s): {}", parent_title, created_tasks.len(), items.join("; "));
    truncate_to_token_budget(&fallback, 256)
}

/// Deterministically compacts `SharedConversationSession.turns` before persistence so
/// multi-turn session recovery stays bounded (retaining the latest `max_recent_turns`
/// and summarizing older turns within `max_total_tokens`).
pub fn compact_shared_session_turns(turns: &[ConversationTurn], max_recent_turns: usize, max_total_tokens: usize) -> Vec<ConversationTurn> {
    if turns.is_empty() || max_total_tokens == 0 { return Vec::new(); }
    let total_tokens: usize = turns.iter().map(|t| estimate_tokens(&t.text)).sum();
    if turns.len() <= max_recent_turns && total_tokens <= max_total_tokens { return turns.to_vec(); }

    let split_idx = turns.len().saturating_sub(max_recent_turns.max(1));
    let older = &turns[..split_idx];
    let recent = &turns[split_idx..];

    let mut remaining = max_total_tokens;
    let mut compacted_older_turn: Option<ConversationTurn> = None;

    if !older.is_empty() && max_total_tokens >= 64 {
        let summary_budget = (max_total_tokens / 4).clamp(48, (max_total_tokens / 2).max(48));
        let per_turn_cap = (summary_budget / older.len().max(1)).clamp(12, 48);
        let mut digest_lines = vec![format!("[Compacted {} earlier session turn(s)]:", older.len())];
        for (idx, t) in older.iter().enumerate() {
            let first_line = t.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            let snippet = truncate_to_token_budget(first_line, per_turn_cap);
            if !snippet.is_empty() { digest_lines.push(format!("- #{}: [{}] {}", idx + 1, t.role, snippet)); }
        }
        let summary_text = truncate_to_token_budget(&digest_lines.join("\n"), summary_budget);
        let used = estimate_tokens(&summary_text);
        if used > 0 && used < remaining {
            remaining -= used;
            compacted_older_turn = Some(ConversationTurn { role: "user".to_string(), text: summary_text });
        }
    }

    let mut kept_recent_rev: Vec<ConversationTurn> = Vec::with_capacity(recent.len());
    let per_recent_soft_cap = (remaining / recent.len().max(1)).max(64);
    for turn in recent.iter().rev() {
        if remaining == 0 { break; }
        let tok = estimate_tokens(&turn.text);
        if tok <= remaining {
            remaining -= tok;
            kept_recent_rev.push(turn.clone());
        } else {
            let cap = remaining.min(per_recent_soft_cap.max(remaining));
            let truncated = truncate_to_token_budget(&turn.text, cap);
            let used = estimate_tokens(&truncated);
            if used > 0 && used <= remaining { kept_recent_rev.push(ConversationTurn { role: turn.role.clone(), text: truncated }); }
            break;
        }
    }
    kept_recent_rev.reverse();

    let mut out = Vec::with_capacity(kept_recent_rev.len() + 1);
    if let Some(summary_turn) = compacted_older_turn { out.push(summary_turn); }
    out.extend(kept_recent_rev);
    out
}

pub(super) fn workspace_arch_map_cache() -> &'static StdMutex<HashMap<PathBuf, (String, String)>> {
    static CACHE: OnceLock<StdMutex<HashMap<PathBuf, (String, String)>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(super) fn path_mtime_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    Some((meta.len(), mtime))
}

pub(super) fn compute_workspace_arch_fingerprint(workspace_root: &Path) -> String {
    let mut parts = Vec::new();
    if let Some((len, mt)) = path_mtime_stamp(workspace_root) { parts.push(format!("root:{len}:{mt}")); }
    for rel in [
        "Cargo.toml", "package.json", "pyproject.toml", "go.mod", "crates", "src", "web", "web/src", "packages", "apps",
    ] {
        let p = workspace_root.join(rel);
        if let Some((len, mt)) = path_mtime_stamp(&p) { parts.push(format!("{rel}:{len}:{mt}")); }
    }
    let crates_dir = workspace_root.join("crates");
    if let Ok(entries) = std::fs::read_dir(&crates_dir) {
        let mut names: Vec<String> = entries.filter_map(|e| e.ok()).filter(|e| e.file_type().ok().is_some_and(|ft| ft.is_dir())).filter_map(|e| e.file_name().into_string().ok()).collect();
        names.sort();
        for name in names {
            let cdir = crates_dir.join(&name);
            if let Some((len, mt)) = path_mtime_stamp(&cdir.join("Cargo.toml")) { parts.push(format!("c/{name}/Cargo.toml:{len}:{mt}")); }
            if let Some((len, mt)) = path_mtime_stamp(&cdir.join("src")) { parts.push(format!("c/{name}/src:{len}:{mt}")); }
        }
    }
    sha256_hex(parts.join("|").as_bytes())
}

pub(super) fn read_first_rust_doc_line(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines().take(8) {
        let trimmed = line.trim();
        if let Some(doc) = trimmed.strip_prefix("//!") {
            let clean = doc.trim();
            if !clean.is_empty() { return Some(clean.to_string()); }
        }
    }
    None
}

pub(super) fn collect_hot_source_files(workspace_root: &Path, dir: &Path, depth: usize, out: &mut Vec<(String, usize)>) {
    if depth > 5 || out.len() >= 256 { return; }
    let Ok(entries) = std::fs::read_dir(dir) else { return; };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();

    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue; };
        if matches!(name, "target" | "node_modules" | ".git" | ".lokiro" | "dist" | "build" | ".next" | ".agents") || name.starts_with('.')
        { continue; }
        if path.is_dir() { collect_hot_source_files(workspace_root, &path, depth + 1, out); } else if path.is_file() {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if matches!(ext, "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "sql")
                && let Ok(meta) = std::fs::metadata(&path)
                && meta.len() <= 2 * 1024 * 1024
                && let Ok(content) = std::fs::read_to_string(&path)
            {
                let line_count = content.lines().count();
                let rel = path.strip_prefix(workspace_root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                out.push((rel, line_count));
            }
        }
    }
}

/// Builds and caches (by directory/manifest mtime fingerprint) a compact, deterministic
/// Workspace Architecture & Hot-File Map + `lokiro` MCP tool signature quick-reference
/// bounded to `WORKSPACE_ARCH_MAP_MAX_TOKENS` (~800-1,050 tokens).
pub fn build_or_get_workspace_arch_map(workspace_root: &Path) -> String {
    if !workspace_root.is_dir() { return String::new(); }
    let key = workspace_root.to_path_buf();
    let fingerprint = compute_workspace_arch_fingerprint(workspace_root);

    if let Ok(guard) = workspace_arch_map_cache().lock()
        && let Some((cached_fp, cached_map)) = guard.get(&key)
        && cached_fp == &fingerprint
    { return cached_map.clone(); }

    let mut sections: Vec<String> = Vec::new();
    sections.push("### Workspace Architecture & Hot-File Map (Auto-Cached)".to_string());

    // 1. Crate / module responsibilities
    let mut module_lines: Vec<String> = Vec::new();
    let crates_dir = workspace_root.join("crates");
    if crates_dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(&crates_dir)
    {
        let mut crate_names: Vec<String> = entries.filter_map(|e| e.ok()).filter(|e| e.file_type().ok().is_some_and(|ft| ft.is_dir())).filter_map(|e| e.file_name().into_string().ok()).collect();
        crate_names.sort();
        for cname in crate_names {
            let cdir = crates_dir.join(&cname);
            let doc = read_first_rust_doc_line(&cdir.join("src/lib.rs")).or_else(|| read_first_rust_doc_line(&cdir.join("src/main.rs"))).unwrap_or_else(|| "Workspace crate".to_string());
            module_lines.push(format!("- `crates/{cname}`: {}", truncate_to_token_budget(&doc, 24)));
        }
    }
    let web_pkg = workspace_root.join("web/package.json");
    if web_pkg.is_file() {
        let desc = std::fs::read_to_string(&web_pkg).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| {
                v.get("description").or_else(|| v.get("name")).and_then(Value::as_str).map(ToString::to_string)
            }).unwrap_or_else(|| "Web frontend".to_string());
        module_lines.push(format!("- `web/`: {}", truncate_to_token_budget(&desc, 20)));
    }
    if module_lines.is_empty() && workspace_root.join("src").is_dir() {
        let doc = read_first_rust_doc_line(&workspace_root.join("src/lib.rs")).or_else(|| read_first_rust_doc_line(&workspace_root.join("src/main.rs"))).unwrap_or_else(|| "Primary source directory".to_string());
        module_lines.push(format!("- `src/`: {}", truncate_to_token_budget(&doc, 24)));
    }
    if !module_lines.is_empty() { sections.push(format!("Modules:\n{}", module_lines.join("\n"))); }

    // 2. Hot source files with line counts (helps agents target line ranges instead of blind full-file scans)
    let mut files = Vec::new();
    collect_hot_source_files(workspace_root, workspace_root, 0, &mut files);
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if !files.is_empty() {
        let hot_lines: Vec<String> = files.into_iter().take(16).map(|(rel, lines)| format!("- `{rel}` ({lines} lines)")).collect();
        sections.push(format!("Hot Files (prefer targeted line-range reads):\n{}", hot_lines.join("\n")));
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

    let rendered = truncate_to_token_budget(&sections.join("\n\n"), WORKSPACE_ARCH_MAP_MAX_TOKENS);

    if let Ok(mut guard) = workspace_arch_map_cache().lock() {
        if guard.len() >= 64 { guard.clear(); }
        guard.insert(key, (fingerprint, rendered.clone()));
    }

    rendered
}

pub(super) async fn save_shared_session(store: &lokiro_store::Store, scope_key: &str, parent_task_id: &str, session: &SharedConversationSession) {
    let compacted_turns = compact_shared_session_turns(&session.turns, DEFAULT_SHARED_SESSION_RECENT_TURNS, DEFAULT_SHARED_SESSION_MAX_TOKENS);
    let v2 = PersistedSharedSessionV2 {
        version: 2, frozen_system_prompt: session.frozen_system_prompt.clone(), prefix_sha256: session.prefix_sha256.clone(), seen_doc_versions: session.seen_doc_versions.clone(), seen_message_ids: session.seen_message_ids.clone(),
        seen_handoff_fingerprints: session.seen_handoff_fingerprints.clone(), seen_supplement_count: session.seen_supplement_count, seen_task_ids: session.seen_task_ids.clone(), turns: compacted_turns,
    };
    let turns_json = serde_json::to_value(&v2).unwrap_or_else(|_| json!({ "version": 2, "turns": [] }));
    let _ = store.upsert_shared_session(SharedSessionRecord {
            scope_key: scope_key.to_string(), parent_task_id: parent_task_id.to_string(), conversation_id: session.conversation_id.clone(), provider: session.provider,
            transport: session.transport, model: session.model.clone(), turns_json, updated_at: Utc::now(),
        }).await;
}

pub(super) fn append_session_turn_bounded(turns: &mut Vec<ConversationTurn>, user_text: String, assistant_text: String) {
    let bounded_user = if user_text.chars().count() > MAX_STORED_TURN_CHARS * 2 {
        truncate_text_bounded(&user_text, MAX_STORED_TURN_CHARS * 2)
    } else { user_text };
    let bounded_assistant = truncate_text_bounded(&assistant_text, MAX_STORED_TURN_CHARS);

    turns.push(ConversationTurn { role: "user".to_string(), text: bounded_user });
    turns.push(ConversationTurn { role: "assistant".to_string(), text: bounded_assistant });

    let total_tokens: usize = turns.iter().map(|t| estimate_tokens(&t.text)).sum();
    if total_tokens > MAX_SESSION_HISTORY_TOKENS && turns.len() > 6 {
        // Keep Turn 0 (indices 0..2: decompose/anchor pair) and the last 4 turns intact;
        // compact middle turns [2..turns.len()-4] into a single concise summary pair.
        let split_end = turns.len().saturating_sub(4);
        let middle = &turns[2..split_end];
        let compacted_snippets: Vec<String> = middle.iter().map(|t| {
                let single_line = t.text.lines().next().unwrap_or("").trim();
                format!("[{}]: {}", t.role, truncate_text_bounded(single_line, 240))
            }).collect();
        let summary_user = format!("[Compacted {} intermediate conversation turns]\n{}", middle.len(), truncate_text_bounded(&compacted_snippets.join("\n"), 2_000));
        let summary_assistant =
            "Acknowledged prior intermediate turns; continuing with latest context.".to_string();

        let mut next = Vec::with_capacity(8);
        next.extend_from_slice(&turns[..2]);
        next.push(ConversationTurn { role: "user".to_string(), text: summary_user });
        next.push(ConversationTurn { role: "assistant".to_string(), text: summary_assistant });
        next.extend_from_slice(&turns[split_end..]);
        *turns = next;
    }
}
