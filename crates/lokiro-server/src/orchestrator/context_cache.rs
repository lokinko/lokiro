use std::io::{BufRead, BufReader, Read};

use super::*;

pub use lokiro_core::sanitize_context_summary;

/// Default number of most-recent turns preserved verbatim during shared session compaction.
pub const DEFAULT_SHARED_SESSION_RECENT_TURNS: usize = 6;
/// Default total token ceiling enforced on persisted `SharedConversationSession.turns`.
pub const DEFAULT_SHARED_SESSION_MAX_TOKENS: usize = 4_096;
/// Maximum tokens kept for the auto-cached Workspace Architecture & Hot-File Map.
pub const WORKSPACE_ARCH_MAP_MAX_TOKENS: usize = 1_050;
/// Maximum tokens kept for per-task scoped file & symbol hints in the volatile task delta.
pub const SCOPED_FILE_HINTS_MAX_TOKENS: usize = 320;

/// Canonical single-window session key for all tasks within a sequential workflow run.
pub fn single_window_run_session_key(run_id: &str) -> String {
    format!("window:run:{run_id}")
}

/// Canonical single-window continuity session key persisted at workspace level.
pub fn single_window_workspace_session_key(workspace_id: &str) -> String {
    format!("window:ws:{workspace_id}")
}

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
    #[serde(default)] pub(super) pending_incremental_notes: Vec<IncrementalDialogueNote>,
    #[serde(default)] pub(super) delivered_incremental_note_ids: Vec<String>,
    #[serde(default)] pub(super) window_task_sequence: Vec<String>,
    #[serde(default)] pub(super) clarification_rounds_by_task: BTreeMap<String, u32>,
    #[serde(default)] pub(super) turns: Vec<ConversationTurn>,
}

const fn default_session_schema_version() -> u32 { 2 }

pub(super) async fn load_shared_session(store: &lokiro_store::Store, scope_key: &str, parent_task_id: &str) -> Option<SharedConversationSession> {
    let rec = store.get_shared_session(scope_key, parent_task_id).await.ok().flatten()?;
    let mut sess = new_shared_session(rec.conversation_id, rec.provider, rec.transport, rec.model, Vec::new());
    if rec.turns_json.is_object() {
        let v2 = serde_json::from_value::<PersistedSharedSessionV2>(rec.turns_json).unwrap_or_default();
        (
            sess.turns, sess.frozen_system_prompt, sess.prefix_sha256, sess.seen_doc_versions,
            sess.seen_message_ids, sess.seen_handoff_fingerprints, sess.seen_supplement_count, sess.seen_task_ids,
            sess.pending_incremental_notes, sess.delivered_incremental_note_ids, sess.window_task_sequence, sess.clarification_rounds_by_task,
        ) = (
            v2.turns, v2.frozen_system_prompt, v2.prefix_sha256, v2.seen_doc_versions,
            v2.seen_message_ids, v2.seen_handoff_fingerprints, v2.seen_supplement_count, v2.seen_task_ids,
            v2.pending_incremental_notes, v2.delivered_incremental_note_ids, v2.window_task_sequence, v2.clarification_rounds_by_task,
        );
    } else {
        sess.turns = serde_json::from_value::<Vec<ConversationTurn>>(rec.turns_json).unwrap_or_default();
    }
    Some(sess)
}

/// Derives a deterministic `<= 64`-character KV-cache routing key (`lokiro:<ws8>:<prefix16>`).
pub fn derive_prefix_cache_key(workspace_id: &str, system_prefix: &str) -> String {
    lokiro_core::derive_prompt_cache_key(workspace_id, &short_sha256(system_prefix))
}

/// Cleans a Planner `decomposition_summary`, falling back to a compact structured overview of created subtasks.
pub fn sanitize_decomposition_summary(raw_summary: &str, parent_title: &str, created_tasks: &[TaskNode]) -> String {
    let cleaned = sanitize_context_summary(raw_summary, 256);
    if !cleaned.is_empty() { return cleaned; }
    if created_tasks.is_empty() { return String::new(); }
    let items: Vec<String> = created_tasks.iter().map(|t| format!("{} [{}]", t.title, if t.write_scope.is_empty() { "unrestricted".into() } else { t.write_scope.join(", ") })).collect();
    truncate_to_token_budget(&format!("Decomposed '{}' into {} subtask(s): {}", parent_title, created_tasks.len(), items.join("; ")), 256)
}

/// Deterministically compacts `SharedConversationSession.turns` before persistence so multi-turn session recovery stays bounded.
pub fn compact_shared_session_turns(turns: &[ConversationTurn], max_recent_turns: usize, max_total_tokens: usize) -> Vec<ConversationTurn> {
    if turns.is_empty() || max_total_tokens == 0 { return Vec::new(); }
    if turns.len() <= max_recent_turns && turns.iter().map(|t| estimate_tokens(&t.text)).sum::<usize>() <= max_total_tokens { return turns.to_vec(); }

    let (older, recent) = turns.split_at(turns.len().saturating_sub(max_recent_turns.max(1)));
    let (mut remaining, mut compacted_older) = (max_total_tokens, None);
    if !older.is_empty() && max_total_tokens >= 64 {
        let summary_budget = (max_total_tokens / 4).clamp(48, (max_total_tokens / 2).max(48));
        let per_turn_cap = (summary_budget / older.len().max(1)).clamp(12, 48);
        let mut lines = vec![format!("[Compacted {} earlier session turn(s)]:", older.len())];
        for (idx, t) in older.iter().enumerate() {
            let snippet = truncate_to_token_budget(t.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(""), per_turn_cap);
            if !snippet.is_empty() { lines.push(format!("- #{}: [{}] {}", idx + 1, t.role, snippet)); }
        }
        let summary_text = truncate_to_token_budget(&lines.join("\n"), summary_budget);
        let used = estimate_tokens(&summary_text);
        if used > 0 && used < remaining { remaining -= used; compacted_older = Some(ConversationTurn { role: "user".into(), text: summary_text }); }
    }

    let mut kept_rev = Vec::with_capacity(recent.len());
    let per_recent_cap = (remaining / recent.len().max(1)).max(64);
    for turn in recent.iter().rev() {
        if remaining == 0 { break; }
        let tok = estimate_tokens(&turn.text);
        if tok <= remaining { remaining -= tok; kept_rev.push(turn.clone()); } else {
            let truncated = truncate_to_token_budget(&turn.text, remaining.min(per_recent_cap.max(remaining)));
            let used = estimate_tokens(&truncated);
            if used > 0 && used <= remaining { kept_rev.push(ConversationTurn { role: turn.role.clone(), text: truncated }); }
            break;
        }
    }
    kept_rev.reverse();
    let mut out = Vec::with_capacity(kept_rev.len() + 1);
    if let Some(s) = compacted_older { out.push(s); }
    out.extend(kept_rev);
    out
}

/// Filters and sanitizes prior shared-window turns before passing them into
/// `AntigravityConversationAdapter`'s `CreateConversation` fallback resume block.
///
/// Unlike stateful API transports (`CodexApi`/`GeminiApi`) that send structured message
/// arrays, `AntigravityConversation` embeds `conversation_history` verbatim as plain text
/// under `## Prior Conversation Resume Context`. Re-injecting raw Lokiro task/planning
/// prompts bloats prompts and echoes prior task IDs, titles, or worktree paths into new
/// turns. Keep concise non-boilerplate user turns (such as clarification replies) and
/// sanitized assistant summaries bounded to 240 tokens each.
pub(super) fn sanitize_antigravity_fallback_history(turns: &[ConversationTurn]) -> Vec<ConversationTurn> {
    const USER_BOILERPLATE_MARKERS: &[&str] = &[
        "Lokiro workflow task `",
        "Top-Down planning",
        "Working directory: `",
        "## Task\nTitle:",
        "Lokiro Workspace `",
        "You are executing Lokiro",
    ];
    let mut sanitized = Vec::with_capacity(turns.len());
    for turn in turns {
        let trimmed = turn.text.trim();
        if trimmed.is_empty() { continue; }
        let role_lower = turn.role.trim().to_ascii_lowercase();
        if role_lower == "user" {
            if USER_BOILERPLATE_MARKERS.iter().any(|marker| trimmed.contains(marker)) {
                continue;
            }
            let bounded = truncate_to_token_budget(trimmed, 240);
            if !bounded.is_empty() {
                sanitized.push(ConversationTurn { role: turn.role.clone(), text: bounded });
            }
        } else {
            let cleaned = sanitize_context_summary(trimmed, 240);
            if !cleaned.is_empty() {
                sanitized.push(ConversationTurn { role: turn.role.clone(), text: cleaned });
            }
        }
    }
    sanitized
}

fn workspace_arch_map_cache() -> &'static StdMutex<HashMap<PathBuf, (String, String)>> {
    static CACHE: OnceLock<StdMutex<HashMap<PathBuf, (String, String)>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn path_mtime_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0)))
}

fn is_ignored_dir_name(name: &str) -> bool { matches!(name, "target" | "node_modules" | ".git" | ".lokiro" | "dist" | "build" | ".next" | ".agents") || name.starts_with('.') }
fn is_supported_source_ext(ext: &str) -> bool { matches!(ext, "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "sql") }

fn is_test_source_path(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    if lower.starts_with("tests/") || lower.contains("/tests/") || lower.contains("/__tests__/") || lower.starts_with("__tests__/") { return true; }
    let name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    const SUFFIXES: &[&str] = &[".test.ts", ".test.tsx", ".test.js", ".test.jsx", ".spec.ts", ".spec.tsx", ".spec.js", ".spec.jsx", "_test.rs", "_tests.rs", "_test.go", "_test.py"];
    SUFFIXES.iter().any(|s| name.ends_with(s)) || (name.starts_with("test_") && name.ends_with(".py"))
}

fn list_sorted_subdirs(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new(); };
    let mut names: Vec<String> = entries.filter_map(|e| e.ok()).filter(|e| e.file_type().ok().is_some_and(|ft| ft.is_dir())).filter_map(|e| e.file_name().into_string().ok()).collect();
    names.sort();
    names
}

fn collect_dir_fingerprint(workspace_root: &Path, dir: &Path, depth: usize, parts: &mut Vec<String>, dirs_visited: &mut usize) {
    if depth > 5 || *dirs_visited >= 256 || !dir.is_dir() { return; }
    *dirs_visited += 1;
    let rel_dir = dir.strip_prefix(workspace_root).unwrap_or(dir).to_string_lossy().replace('\\', "/");
    let Ok(entries) = std::fs::read_dir(dir) else { return; };
    let (mut subdirs, mut files, mut bytes, mut max_mt) = (Vec::new(), 0usize, 0u64, 0u128);
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue; };
        if is_ignored_dir_name(name) { continue; }
        let Ok(meta) = entry.metadata() else { continue; };
        if meta.is_dir() { subdirs.push(path); } else if meta.is_file() && is_supported_source_ext(path.extension().and_then(|e| e.to_str()).unwrap_or("")) {
            files += 1;
            bytes = bytes.saturating_add(meta.len());
            max_mt = max_mt.max(meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0));
        }
    }
    parts.push(format!("d/{rel_dir}:{}:{files}:{bytes}:{max_mt}", path_mtime_stamp(dir).map(|(_, mt)| mt).unwrap_or(0)));
    subdirs.sort();
    for sub in subdirs { collect_dir_fingerprint(workspace_root, &sub, depth + 1, parts, dirs_visited); }
}

fn compute_workspace_arch_fingerprint(workspace_root: &Path) -> String {
    let mut parts = Vec::new();
    if let Some((len, mt)) = path_mtime_stamp(workspace_root) { parts.push(format!("root:{len}:{mt}")); }
    for rel in ["Cargo.toml", "package.json", "pyproject.toml", "go.mod", "crates", "src", "web", "web/src", "packages", "apps"] {
        if let Some((len, mt)) = path_mtime_stamp(&workspace_root.join(rel)) { parts.push(format!("{rel}:{len}:{mt}")); }
    }
    let (mut dirs_visited, crates_dir) = (0usize, workspace_root.join("crates"));
    for name in list_sorted_subdirs(&crates_dir) {
        let cdir = crates_dir.join(&name);
        if let Some((len, mt)) = path_mtime_stamp(&cdir.join("Cargo.toml")) { parts.push(format!("c/{name}/Cargo.toml:{len}:{mt}")); }
        let csrc = cdir.join("src");
        if csrc.is_dir() { collect_dir_fingerprint(workspace_root, &csrc, 0, &mut parts, &mut dirs_visited); }
    }
    for nested in ["web/src", "src", "packages", "apps"] {
        let dir = workspace_root.join(nested);
        if dir.is_dir() { collect_dir_fingerprint(workspace_root, &dir, 0, &mut parts, &mut dirs_visited); }
    }
    sha256_hex(parts.join("|").as_bytes())
}

fn read_crate_doc_line(dir: &Path, fallback: &str) -> String {
    for rel in ["src/lib.rs", "src/main.rs"] {
        if let Ok(file) = std::fs::File::open(dir.join(rel))
            && let Some(doc) = BufReader::new(file).lines().take(8).flatten().find_map(|l| l.trim().strip_prefix("//!").map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
        { return doc; }
    }
    fallback.to_string()
}

fn count_file_lines_streaming(path: &Path) -> Option<usize> {
    let (mut file, mut buf, mut lines, mut total_bytes, mut last_byte) = (std::fs::File::open(path).ok()?, [0u8; 8192], 0usize, 0usize, 0u8);
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 { break; }
        total_bytes += n;
        last_byte = buf[n - 1];
        lines += buf[..n].iter().filter(|&&b| b == b'\n').count();
    }
    if total_bytes > 0 && last_byte != b'\n' { lines += 1; }
    Some(lines)
}

fn walk_source_files<F: FnMut(&Path, &str) -> bool>(dir: &Path, depth: usize, stop: &mut F) {
    if depth > 6 { return; }
    let Ok(entries) = std::fs::read_dir(dir) else { return; };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();
    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue; };
        if is_ignored_dir_name(name) { continue; }
        if path.is_dir() { walk_source_files(&path, depth + 1, stop); }
        else if path.is_file() && stop(&path, path.extension().and_then(|e| e.to_str()).unwrap_or("")) { break; }
    }
}

fn extract_symbol_anchor(ext: &str, line: &str) -> Option<String> {
    const RS: &[(&str, &str)] = &[("pub async fn ", "fn"), ("pub fn ", "fn"), ("pub(crate) async fn ", "fn"), ("pub(crate) fn ", "fn"), ("pub(super) async fn ", "fn"), ("pub(super) fn ", "fn"), ("pub struct ", "struct"), ("pub enum ", "enum"), ("pub trait ", "trait")];
    const JS: &[(&str, &str)] = &[("export default async function ", "fn"), ("export default function ", "fn"), ("export async function ", "fn"), ("export function ", "fn"), ("export interface ", "interface"), ("export type ", "type"), ("export class ", "class"), ("export const ", "const")];
    const PY: &[(&str, &str)] = &[("async def ", "def"), ("def ", "def"), ("class ", "class")];
    const GO: &[(&str, &str)] = &[("func ", "func"), ("type ", "type")];
    let (rules, allow_dollar, skip_under) = match ext { "rs" => (RS, false, false), "ts" | "tsx" | "js" | "jsx" => (JS, true, false), "py" => (PY, false, true), "go" => (GO, false, false), _ => return None };
    let trimmed = line.trim();
    for &(prefix, kind) in rules {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let ident: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || (allow_dollar && *c == '$')).collect();
            if !ident.is_empty() && (!skip_under || !ident.starts_with('_')) { return Some(format!("{kind} {ident}")); }
        }
    }
    None
}

fn inspect_file_lines_and_symbols(path: &Path, max_symbols: usize) -> Option<(usize, Vec<String>)> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let (mut line_count, mut symbols) = (0usize, Vec::new());
    for line_res in BufReader::new(std::fs::File::open(path).ok()?).lines() {
        let Ok(line) = line_res else { break; };
        line_count += 1;
        if symbols.len() < max_symbols && let Some(sym) = extract_symbol_anchor(ext, &line) { symbols.push(format!("{sym} (L{line_count})")); }
    }
    Some((line_count, symbols))
}

/// Generates a compact list of workspace source files matching `write_scope`/`read_scope`,
/// annotated with line counts and key top-level symbol anchors.
pub fn build_scoped_file_hints(workspace_root: &Path, write_scope: &[String], read_scope: &[String], max_tokens: usize) -> String {
    if !workspace_root.is_dir() || max_tokens == 0 || (write_scope.is_empty() && read_scope.is_empty()) { return String::new(); }
    let (mut matched, mut scanned) = (Vec::new(), 0usize);
    walk_source_files(workspace_root, 0, &mut |path, ext| {
        if scanned >= 4096 || matched.len() >= 64 { return true; }
        scanned += 1;
        if is_supported_source_ext(ext) {
            let rel = path.strip_prefix(workspace_root).unwrap_or(path).to_string_lossy().replace('\\', "/");
            let rel_slice = std::slice::from_ref(&rel);
            let in_write = !write_scope.is_empty() && scopes_overlap(rel_slice, write_scope);
            let in_read = !in_write && !read_scope.is_empty() && scopes_overlap(rel_slice, read_scope);
            if in_write || in_read { matched.push((rel, path.to_path_buf(), in_write)); }
        }
        scanned >= 4096 || matched.len() >= 64
    });
    if matched.is_empty() { return String::new(); }
    matched.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let mut lines = vec!["## Scoped File Hints".to_string()];
    for (rel, abs_path, is_write) in matched.into_iter().take(16) {
        if std::fs::metadata(&abs_path).is_ok_and(|m| m.len() <= 2 * 1024 * 1024) && let Some((lc, syms)) = inspect_file_lines_and_symbols(&abs_path, 6) {
            let mode = if is_write { "write" } else { "read" };
            lines.push(if syms.is_empty() { format!("- `{rel}` ({lc} lines, {mode})") } else { format!("- `{rel}` ({lc} lines, {mode}): {}", syms.join(", ")) });
        }
    }
    if lines.len() <= 1 { String::new() } else { truncate_to_token_budget(&lines.join("\n"), max_tokens) }
}

/// Builds and caches (by directory/manifest mtime fingerprint) a compact, deterministic
/// Workspace Architecture & Hot-File Map + `lokiro` MCP tool signature quick-reference.
pub fn build_or_get_workspace_arch_map(workspace_root: &Path) -> String {
    if !workspace_root.is_dir() { return String::new(); }
    let (key, fingerprint) = (workspace_root.to_path_buf(), compute_workspace_arch_fingerprint(workspace_root));
    if let Ok(guard) = workspace_arch_map_cache().lock() && let Some((fp, map)) = guard.get(&key) && fp == &fingerprint { return map.clone(); }

    let mut sections = vec!["### Workspace Architecture & Hot-File Map (Auto-Cached)".to_string()];
    let mut module_lines: Vec<String> = list_sorted_subdirs(&workspace_root.join("crates")).into_iter()
        .map(|c| format!("- `crates/{c}`: {}", truncate_to_token_budget(&read_crate_doc_line(&workspace_root.join("crates").join(&c), "Workspace crate"), 24))).collect();
    let web_pkg = workspace_root.join("web/package.json");
    if web_pkg.is_file() {
        let desc = std::fs::read_to_string(&web_pkg).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.get("description").or_else(|| v.get("name")).and_then(Value::as_str).map(ToString::to_string)).unwrap_or_else(|| "Web frontend".into());
        module_lines.push(format!("- `web/`: {}", truncate_to_token_budget(&desc, 20)));
    }
    if module_lines.is_empty() && workspace_root.join("src").is_dir() {
        module_lines.push(format!("- `src/`: {}", truncate_to_token_budget(&read_crate_doc_line(workspace_root, "Primary source directory"), 24)));
    }
    if !module_lines.is_empty() { sections.push(format!("Modules:\n{}", module_lines.join("\n"))); }

    let mut files = Vec::new();
    walk_source_files(workspace_root, 0, &mut |path, ext| {
        if files.len() >= 4096 { return true; }
        if is_supported_source_ext(ext) && std::fs::metadata(path).is_ok_and(|m| m.len() <= 2 * 1024 * 1024) && let Some(lc) = count_file_lines_streaming(path) {
            files.push((path.strip_prefix(workspace_root).unwrap_or(path).to_string_lossy().replace('\\', "/"), lc));
        }
        files.len() >= 4096
    });
    let (mut test_files, mut prod_files): (Vec<_>, Vec<_>) = files.into_iter().partition(|(rel, _)| is_test_source_path(rel));
    prod_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    test_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let hot_lines: Vec<String> = if !prod_files.is_empty() {
        let mut lines: Vec<String> = prod_files.into_iter().take(if test_files.is_empty() { 16 } else { 14 }).map(|(r, l)| format!("- `{r}` ({l} lines)")).collect();
        if !test_files.is_empty() { lines.push(format!("- Test Suites: {}", test_files.into_iter().take(3).map(|(r, l)| format!("`{r}` ({l} lines)")).collect::<Vec<_>>().join(", "))); }
        lines
    } else { test_files.into_iter().take(16).map(|(r, l)| format!("- `{r}` ({l} lines)")).collect() };
    if !hot_lines.is_empty() { sections.push(format!("Hot Files (prefer targeted line-range reads):\n{}", hot_lines.join("\n"))); }

    sections.push(
        "Lokiro MCP Quick-Ref:\n\
         - `task_create_subtask(workspace_id, parent_task_id, title, description, agent_id, write_scope?, read_scope?, isolation_mode?)`\n\
         - `task_report_progress(workspace_id, task_id, agent_id, percent?, message, run_id?)`\n\
         - `task_submit_handoff(workspace_id, task_id, agent_id, handoff_summary, run_id?, diff_summary?)`\n\
         - `context_get_packet(workspace_id, task_id, run_id?, token_budget?)`\n\
         - `context_propose_patch(workspace_id, doc_id, base_version, proposed_content, diff_summary, rationale, agent_id, task_id?)`\n\
         - `peer_discover(workspace_id, agent_id, task_id?, run_id?)`\n\
         - `discussion_read(workspace_id, channel_id, agent_id, run_id?, task_id?)` | `discussion_post(workspace_id, channel_id, agent_id, content, run_id?, task_id?)`".into(),
    );
    let rendered = truncate_to_token_budget(&sections.join("\n\n"), WORKSPACE_ARCH_MAP_MAX_TOKENS);
    if let Ok(mut guard) = workspace_arch_map_cache().lock() { if guard.len() >= 64 { guard.clear(); } guard.insert(key, (fingerprint, rendered.clone())); }
    rendered
}

/// Number of recent turns retained verbatim for single-window multi-task sessions so
/// sequential KV-cache prefixes (especially Gemini `contents[]`) stay byte-identical.
pub const SINGLE_WINDOW_SESSION_RECENT_TURNS: usize = 16;

pub(super) async fn save_shared_session(store: &lokiro_store::Store, scope_key: &str, parent_task_id: &str, session: &SharedConversationSession) {
    save_shared_session_with_limits(store, scope_key, parent_task_id, session, DEFAULT_SHARED_SESSION_RECENT_TURNS, DEFAULT_SHARED_SESSION_MAX_TOKENS).await;
}

pub(super) async fn save_shared_session_with_limits(
    store: &lokiro_store::Store, scope_key: &str, parent_task_id: &str, session: &SharedConversationSession, max_recent_turns: usize, max_total_tokens: usize,
) {
    let v2 = PersistedSharedSessionV2 {
        version: 2, frozen_system_prompt: session.frozen_system_prompt.clone(), prefix_sha256: session.prefix_sha256.clone(),
        seen_doc_versions: session.seen_doc_versions.clone(), seen_message_ids: session.seen_message_ids.clone(), seen_handoff_fingerprints: session.seen_handoff_fingerprints.clone(),
        seen_supplement_count: session.seen_supplement_count, seen_task_ids: session.seen_task_ids.clone(),
        pending_incremental_notes: session.pending_incremental_notes.clone(), delivered_incremental_note_ids: session.delivered_incremental_note_ids.clone(),
        window_task_sequence: session.window_task_sequence.clone(), clarification_rounds_by_task: session.clarification_rounds_by_task.clone(),
        turns: compact_shared_session_turns(&session.turns, max_recent_turns, max_total_tokens),
    };
    let turns_json = serde_json::to_value(&v2).unwrap_or_else(|_| json!({ "version": 2, "turns": [] }));
    let _ = store.upsert_shared_session(SharedSessionRecord {
        scope_key: scope_key.into(), parent_task_id: parent_task_id.into(), conversation_id: session.conversation_id.clone(),
        provider: session.provider, transport: session.transport, model: session.model.clone(), turns_json, updated_at: Utc::now(),
    }).await;
}

/// Loads the single-window shared session for `run_id`, falling back to the workspace continuity
/// session key (`window:ws:{workspace_id}`) when no run-scoped single-window session exists yet.
pub(super) async fn load_single_window_session(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
) -> Option<SharedConversationSession> {
    let run_key = single_window_run_session_key(run_id);
    if let Some(sess) = load_workspace_shared_session(store, workspace_id, Some(run_id), &run_key).await {
        return Some(sess);
    }
    let ws_scope = workspace_shared_scope(workspace_id, None);
    let ws_key = single_window_workspace_session_key(workspace_id);
    load_shared_session(store, &ws_scope, &ws_key).await
}

/// Persists a single-window shared session under both `window:run:{run_id}` and the workspace
/// continuity key `window:ws:{workspace_id}`.
pub(super) async fn save_single_window_session(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    session: &SharedConversationSession,
) {
    let run_key = single_window_run_session_key(run_id);
    let run_scope = workspace_shared_scope(workspace_id, Some(run_id));
    save_shared_session_with_limits(
        store,
        &run_scope,
        &run_key,
        session,
        SINGLE_WINDOW_SESSION_RECENT_TURNS,
        MAX_SESSION_HISTORY_TOKENS,
    )
    .await;
    let ws_scope = workspace_shared_scope(workspace_id, None);
    let ws_key = single_window_workspace_session_key(workspace_id);
    save_shared_session_with_limits(
        store,
        &ws_scope,
        &ws_key,
        session,
        SINGLE_WINDOW_SESSION_RECENT_TURNS,
        MAX_SESSION_HISTORY_TOKENS,
    )
    .await;
}

pub(super) fn append_session_turn_bounded(turns: &mut Vec<ConversationTurn>, user_text: String, assistant_text: String) {
    let bounded_user = if user_text.chars().count() > MAX_STORED_TURN_CHARS * 2 { truncate_text_bounded(&user_text, MAX_STORED_TURN_CHARS * 2) } else { user_text };
    turns.push(ConversationTurn { role: "user".into(), text: bounded_user });
    turns.push(ConversationTurn { role: "assistant".into(), text: truncate_text_bounded(&assistant_text, MAX_STORED_TURN_CHARS) });
    if turns.iter().map(|t| estimate_tokens(&t.text)).sum::<usize>() > MAX_SESSION_HISTORY_TOKENS && turns.len() > 6 {
        let split_end = turns.len().saturating_sub(4);
        let middle = &turns[2..split_end];
        let snippets: Vec<String> = middle.iter().map(|t| format!("[{}]: {}", t.role, truncate_text_bounded(t.text.lines().next().unwrap_or("").trim(), 240))).collect();
        let mut next = Vec::with_capacity(8);
        next.extend_from_slice(&turns[..2]);
        next.push(ConversationTurn { role: "user".into(), text: format!("[Compacted {} intermediate conversation turns]\n{}", middle.len(), truncate_text_bounded(&snippets.join("\n"), 2_000)) });
        next.push(ConversationTurn { role: "assistant".into(), text: "Acknowledged prior intermediate turns; continuing with latest context.".into() });
        next.extend_from_slice(&turns[split_end..]);
        *turns = next;
    }
}
