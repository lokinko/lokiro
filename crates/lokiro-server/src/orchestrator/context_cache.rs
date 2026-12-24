use std::io::{BufRead, BufReader, Read};

use super::*;

pub use lokiro_core::sanitize_context_summary;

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

pub(super) const fn default_session_schema_version() -> u32 { 2 }

pub(super) async fn load_shared_session(store: &lokiro_store::Store, scope_key: &str, parent_task_id: &str) -> Option<SharedConversationSession> {
    let rec = store.get_shared_session(scope_key, parent_task_id).await.ok().flatten()?;
    if rec.turns_json.is_object() {
        let v2 = serde_json::from_value::<PersistedSharedSessionV2>(rec.turns_json).unwrap_or_default();
        return Some(SharedConversationSession {
            conversation_id: rec.conversation_id, provider: rec.provider, transport: rec.transport, model: rec.model, turns: v2.turns,
            frozen_system_prompt: v2.frozen_system_prompt, prefix_sha256: v2.prefix_sha256, seen_doc_versions: v2.seen_doc_versions, seen_message_ids: v2.seen_message_ids,
            seen_handoff_fingerprints: v2.seen_handoff_fingerprints, seen_supplement_count: v2.seen_supplement_count, seen_task_ids: v2.seen_task_ids,
            pending_incremental_notes: v2.pending_incremental_notes, delivered_incremental_note_ids: v2.delivered_incremental_note_ids,
            window_task_sequence: v2.window_task_sequence, clarification_rounds_by_task: v2.clarification_rounds_by_task,
        });
    }
    let turns = serde_json::from_value::<Vec<ConversationTurn>>(rec.turns_json).unwrap_or_default();
    Some(SharedConversationSession {
        conversation_id: rec.conversation_id, provider: rec.provider, transport: rec.transport, model: rec.model, turns, frozen_system_prompt: None, prefix_sha256: None,
        seen_doc_versions: BTreeMap::new(), seen_message_ids: Vec::new(), seen_handoff_fingerprints: BTreeMap::new(), seen_supplement_count: 0, seen_task_ids: Vec::new(),
        pending_incremental_notes: Vec::new(), delivered_incremental_note_ids: Vec::new(), window_task_sequence: Vec::new(), clarification_rounds_by_task: BTreeMap::new(),
    })
}

/// Default number of most-recent turns preserved verbatim during shared session compaction.
pub const DEFAULT_SHARED_SESSION_RECENT_TURNS: usize = 6;

/// Default total token ceiling enforced on persisted `SharedConversationSession.turns`.
pub const DEFAULT_SHARED_SESSION_MAX_TOKENS: usize = 4_096;

/// Maximum tokens kept for the auto-cached Workspace Architecture & Hot-File Map.
pub const WORKSPACE_ARCH_MAP_MAX_TOKENS: usize = 1_050;

/// Maximum tokens kept for per-task scoped file & symbol hints in the volatile task delta.
pub const SCOPED_FILE_HINTS_MAX_TOKENS: usize = 320;

/// Derives a deterministic `<= 64`-character KV-cache routing key (`lokiro:<ws8>:<prefix16>`)
/// by delegating to `lokiro_core::derive_prompt_cache_key`.
pub fn derive_prefix_cache_key(workspace_id: &str, system_prefix: &str) -> String {
    let prefix_sha = short_sha256(system_prefix);
    lokiro_core::derive_prompt_cache_key(workspace_id, &prefix_sha)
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

fn is_ignored_dir_name(name: &str) -> bool {
    matches!(name, "target" | "node_modules" | ".git" | ".lokiro" | "dist" | "build" | ".next" | ".agents") || name.starts_with('.')
}

fn is_supported_source_ext(ext: &str) -> bool {
    matches!(ext, "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "sql")
}

pub(super) fn is_test_source_path(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    if lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.contains("/__tests__/")
        || lower.starts_with("__tests__/")
    {
        return true;
    }
    let file_name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    file_name.ends_with(".test.ts")
        || file_name.ends_with(".test.tsx")
        || file_name.ends_with(".test.js")
        || file_name.ends_with(".test.jsx")
        || file_name.ends_with(".spec.ts")
        || file_name.ends_with(".spec.tsx")
        || file_name.ends_with(".spec.js")
        || file_name.ends_with(".spec.jsx")
        || file_name.ends_with("_test.rs")
        || file_name.ends_with("_tests.rs")
        || file_name.ends_with("_test.go")
        || file_name.ends_with("_test.py")
        || (file_name.starts_with("test_") && file_name.ends_with(".py"))
}

fn collect_dir_fingerprint(workspace_root: &Path, dir: &Path, depth: usize, parts: &mut Vec<String>, dirs_visited: &mut usize) {
    if depth > 5 || *dirs_visited >= 256 || !dir.is_dir() { return; }
    *dirs_visited += 1;

    let rel_dir = dir.strip_prefix(workspace_root).unwrap_or(dir).to_string_lossy().replace('\\', "/");
    let dir_mt = path_mtime_stamp(dir).map(|(_, mt)| mt).unwrap_or(0);
    let Ok(entries) = std::fs::read_dir(dir) else { return; };

    let mut subdirs = Vec::new();
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    let mut max_file_mt = 0u128;

    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue; };
        if is_ignored_dir_name(name) { continue; }
        let Ok(meta) = entry.metadata() else { continue; };
        if meta.is_dir() {
            subdirs.push(path);
        } else if meta.is_file() {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if is_supported_source_ext(ext) {
                file_count += 1;
                total_bytes = total_bytes.saturating_add(meta.len());
                let mt = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
                if mt > max_file_mt { max_file_mt = mt; }
            }
        }
    }

    parts.push(format!("d/{rel_dir}:{dir_mt}:{file_count}:{total_bytes}:{max_file_mt}"));
    subdirs.sort();
    for sub in subdirs {
        collect_dir_fingerprint(workspace_root, &sub, depth + 1, parts, dirs_visited);
    }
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

    let mut dirs_visited = 0usize;
    let crates_dir = workspace_root.join("crates");
    if let Ok(entries) = std::fs::read_dir(&crates_dir) {
        let mut names: Vec<String> = entries.filter_map(|e| e.ok()).filter(|e| e.file_type().ok().is_some_and(|ft| ft.is_dir())).filter_map(|e| e.file_name().into_string().ok()).collect();
        names.sort();
        for name in names {
            let cdir = crates_dir.join(&name);
            if let Some((len, mt)) = path_mtime_stamp(&cdir.join("Cargo.toml")) { parts.push(format!("c/{name}/Cargo.toml:{len}:{mt}")); }
            let csrc = cdir.join("src");
            if csrc.is_dir() { collect_dir_fingerprint(workspace_root, &csrc, 0, &mut parts, &mut dirs_visited); }
        }
    }
    for nested in ["web/src", "src", "packages", "apps"] {
        let dir = workspace_root.join(nested);
        if dir.is_dir() { collect_dir_fingerprint(workspace_root, &dir, 0, &mut parts, &mut dirs_visited); }
    }
    sha256_hex(parts.join("|").as_bytes())
}

pub(super) fn read_first_rust_doc_line(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    for line in reader.lines().take(8).flatten() {
        let trimmed = line.trim();
        if let Some(doc) = trimmed.strip_prefix("//!") {
            let clean = doc.trim();
            if !clean.is_empty() { return Some(clean.to_string()); }
        }
    }
    None
}

fn count_file_lines_streaming(path: &Path) -> Option<usize> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 8192];
    let mut lines = 0usize;
    let mut total_bytes = 0usize;
    let mut last_byte = 0u8;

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

pub(super) fn collect_hot_source_files(workspace_root: &Path, dir: &Path, depth: usize, out: &mut Vec<(String, usize)>) {
    if depth > 6 || out.len() >= 4096 { return; }
    let Ok(entries) = std::fs::read_dir(dir) else { return; };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();

    for path in paths {
        if out.len() >= 4096 { break; }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue; };
        if is_ignored_dir_name(name) { continue; }
        if path.is_dir() {
            collect_hot_source_files(workspace_root, &path, depth + 1, out);
        } else if path.is_file() {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if is_supported_source_ext(ext)
                && let Ok(meta) = std::fs::metadata(&path)
                && meta.len() <= 2 * 1024 * 1024
                && let Some(line_count) = count_file_lines_streaming(&path)
            {
                let rel = path.strip_prefix(workspace_root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                out.push((rel, line_count));
            }
        }
    }
}

fn extract_symbol_anchor(ext: &str, line: &str) -> Option<String> {
    let trimmed = line.trim();
    match ext {
        "rs" => {
            for prefix in [
                "pub async fn ", "pub fn ", "pub(crate) async fn ", "pub(crate) fn ",
                "pub(super) async fn ", "pub(super) fn ", "pub struct ", "pub enum ", "pub trait ",
            ] {
                if let Some(rest) = trimmed.strip_prefix(prefix) {
                    let ident: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                    if !ident.is_empty() {
                        let kind = if prefix.contains("fn ") { "fn" }
                            else if prefix.contains("struct ") { "struct" }
                            else if prefix.contains("enum ") { "enum" }
                            else { "trait" };
                        return Some(format!("{kind} {ident}"));
                    }
                }
            }
            None
        }
        "ts" | "tsx" | "js" | "jsx" => {
            for prefix in [
                "export default async function ", "export default function ", "export async function ",
                "export function ", "export interface ", "export type ", "export class ", "export const ",
            ] {
                if let Some(rest) = trimmed.strip_prefix(prefix) {
                    let ident: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$').collect();
                    if !ident.is_empty() {
                        let kind = if prefix.contains("function ") { "fn" }
                            else if prefix.contains("interface ") { "interface" }
                            else if prefix.contains("type ") { "type" }
                            else if prefix.contains("class ") { "class" }
                            else { "const" };
                        return Some(format!("{kind} {ident}"));
                    }
                }
            }
            None
        }
        "py" => {
            for prefix in ["async def ", "def ", "class "] {
                if let Some(rest) = trimmed.strip_prefix(prefix) {
                    let ident: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                    if !ident.is_empty() && !ident.starts_with('_') {
                        let kind = if prefix.starts_with("class") { "class" } else { "def" };
                        return Some(format!("{kind} {ident}"));
                    }
                }
            }
            None
        }
        "go" => {
            for prefix in ["func ", "type "] {
                if let Some(rest) = trimmed.strip_prefix(prefix) {
                    let ident: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                    if !ident.is_empty() {
                        return Some(format!("{}{ident}", prefix));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn inspect_file_lines_and_symbols(path: &Path, max_symbols: usize) -> Option<(usize, Vec<String>)> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let file = std::fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut line_count = 0usize;
    let mut symbols = Vec::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else { break; };
        line_count += 1;
        if symbols.len() < max_symbols
            && let Some(sym) = extract_symbol_anchor(ext, &line)
        {
            symbols.push(format!("{sym} (L{line_count})"));
        }
    }
    Some((line_count, symbols))
}

fn collect_scoped_source_paths(
    workspace_root: &Path,
    dir: &Path,
    depth: usize,
    write_scope: &[String],
    read_scope: &[String],
    out: &mut Vec<(String, PathBuf, bool)>,
    scanned: &mut usize,
) {
    if depth > 6 || *scanned >= 4096 || out.len() >= 64 { return; }
    let Ok(entries) = std::fs::read_dir(dir) else { return; };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();

    for path in paths {
        if *scanned >= 4096 || out.len() >= 64 { break; }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue; };
        if is_ignored_dir_name(name) { continue; }
        if path.is_dir() {
            collect_scoped_source_paths(workspace_root, &path, depth + 1, write_scope, read_scope, out, scanned);
        } else if path.is_file() {
            *scanned += 1;
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !is_supported_source_ext(ext) { continue; }
            let rel = path.strip_prefix(workspace_root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            let rel_slice = std::slice::from_ref(&rel);
            let in_write = !write_scope.is_empty() && scopes_overlap(rel_slice, write_scope);
            let in_read = !in_write && !read_scope.is_empty() && scopes_overlap(rel_slice, read_scope);
            if in_write || in_read {
                out.push((rel, path, in_write));
            }
        }
    }
}

/// Generates a compact list of workspace source files matching `write_scope`/`read_scope`,
/// annotated with line counts and key top-level symbol anchors to reduce cold-start exploration.
pub fn build_scoped_file_hints(workspace_root: &Path, write_scope: &[String], read_scope: &[String], max_tokens: usize) -> String {
    if !workspace_root.is_dir() || max_tokens == 0 || (write_scope.is_empty() && read_scope.is_empty()) {
        return String::new();
    }

    let mut matched = Vec::new();
    let mut scanned = 0usize;
    collect_scoped_source_paths(workspace_root, workspace_root, 0, write_scope, read_scope, &mut matched, &mut scanned);
    if matched.is_empty() { return String::new(); }

    // Write-scope files first, then read-scope files; deterministic alphabetical order within each tier.
    matched.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let mut lines = vec!["## Scoped File Hints".to_string()];
    for (rel, abs_path, is_write) in matched.into_iter().take(16) {
        let Ok(meta) = std::fs::metadata(&abs_path) else { continue; };
        if meta.len() > 2 * 1024 * 1024 { continue; }
        let Some((line_count, symbols)) = inspect_file_lines_and_symbols(&abs_path, 6) else { continue; };
        let mode = if is_write { "write" } else { "read" };
        if symbols.is_empty() {
            lines.push(format!("- `{rel}` ({line_count} lines, {mode})"));
        } else {
            lines.push(format!("- `{rel}` ({line_count} lines, {mode}): {}", symbols.join(", ")));
        }
    }

    if lines.len() <= 1 { return String::new(); }
    truncate_to_token_budget(&lines.join("\n"), max_tokens)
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

    // 2. Hot production source files (prioritized ahead of large integration test files)
    let mut files = Vec::new();
    collect_hot_source_files(workspace_root, workspace_root, 0, &mut files);
    let (mut test_files, mut prod_files) =
        files.into_iter().partition::<Vec<_>, _>(|(rel, _)| is_test_source_path(rel));
    prod_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    test_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    if !prod_files.is_empty() {
        let prod_cap = if test_files.is_empty() { 16 } else { 14 };
        let mut hot_lines: Vec<String> = prod_files.into_iter().take(prod_cap).map(|(rel, lines)| format!("- `{rel}` ({lines} lines)")).collect();
        if !test_files.is_empty() {
            let test_summary: Vec<String> = test_files.into_iter().take(3).map(|(rel, lines)| format!("`{rel}` ({lines} lines)")).collect();
            hot_lines.push(format!("- Test Suites: {}", test_summary.join(", ")));
        }
        sections.push(format!("Hot Files (prefer targeted line-range reads):\n{}", hot_lines.join("\n")));
    } else if !test_files.is_empty() {
        let hot_lines: Vec<String> = test_files.into_iter().take(16).map(|(rel, lines)| format!("- `{rel}` ({lines} lines)")).collect();
        sections.push(format!("Hot Files (prefer targeted line-range reads):\n{}", hot_lines.join("\n")));
    }

    // 3. Compact `lokiro` MCP tool quick-reference (strictly aligned with `crates/lokiro-mcp/src/tools.rs`)
    sections.push(
        "Lokiro MCP Quick-Ref:\n\
         - `task_create_subtask(workspace_id, parent_task_id, title, description, agent_id, write_scope?, read_scope?, isolation_mode?)`\n\
         - `task_report_progress(workspace_id, task_id, agent_id, percent?, message, run_id?)`\n\
         - `task_submit_handoff(workspace_id, task_id, agent_id, handoff_summary, run_id?, diff_summary?)`\n\
         - `context_get_packet(workspace_id, task_id, run_id?, token_budget?)`\n\
         - `context_propose_patch(workspace_id, doc_id, base_version, proposed_content, diff_summary, rationale, agent_id, task_id?)`\n\
         - `peer_discover(workspace_id, agent_id, task_id?, run_id?)`\n\
         - `discussion_read(workspace_id, channel_id, agent_id, run_id?, task_id?)` | `discussion_post(workspace_id, channel_id, agent_id, content, run_id?, task_id?)`"
            .to_string(),
    );

    let rendered = truncate_to_token_budget(&sections.join("\n\n"), WORKSPACE_ARCH_MAP_MAX_TOKENS);

    if let Ok(mut guard) = workspace_arch_map_cache().lock() {
        if guard.len() >= 64 { guard.clear(); }
        guard.insert(key, (fingerprint, rendered.clone()));
    }

    rendered
}

/// Number of recent turns retained verbatim for single-window multi-task sessions so
/// sequential KV-cache prefixes (especially Gemini `contents[]`) stay byte-identical.
pub const SINGLE_WINDOW_SESSION_RECENT_TURNS: usize = 16;

pub(super) async fn save_shared_session(store: &lokiro_store::Store, scope_key: &str, parent_task_id: &str, session: &SharedConversationSession) {
    save_shared_session_with_limits(
        store,
        scope_key,
        parent_task_id,
        session,
        DEFAULT_SHARED_SESSION_RECENT_TURNS,
        DEFAULT_SHARED_SESSION_MAX_TOKENS,
    )
    .await;
}

pub(super) async fn save_shared_session_with_limits(
    store: &lokiro_store::Store,
    scope_key: &str,
    parent_task_id: &str,
    session: &SharedConversationSession,
    max_recent_turns: usize,
    max_total_tokens: usize,
) {
    let compacted_turns = compact_shared_session_turns(&session.turns, max_recent_turns, max_total_tokens);
    let v2 = PersistedSharedSessionV2 {
        version: 2, frozen_system_prompt: session.frozen_system_prompt.clone(), prefix_sha256: session.prefix_sha256.clone(), seen_doc_versions: session.seen_doc_versions.clone(), seen_message_ids: session.seen_message_ids.clone(),
        seen_handoff_fingerprints: session.seen_handoff_fingerprints.clone(), seen_supplement_count: session.seen_supplement_count, seen_task_ids: session.seen_task_ids.clone(),
        pending_incremental_notes: session.pending_incremental_notes.clone(), delivered_incremental_note_ids: session.delivered_incremental_note_ids.clone(),
        window_task_sequence: session.window_task_sequence.clone(), clarification_rounds_by_task: session.clarification_rounds_by_task.clone(),
        turns: compacted_turns,
    };
    let turns_json = serde_json::to_value(&v2).unwrap_or_else(|_| json!({ "version": 2, "turns": [] }));
    let _ = store.upsert_shared_session(SharedSessionRecord {
            scope_key: scope_key.to_string(), parent_task_id: parent_task_id.to_string(), conversation_id: session.conversation_id.clone(), provider: session.provider,
            transport: session.transport, model: session.model.clone(), turns_json, updated_at: Utc::now(),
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
