//! Local filesystem and SQLite discovery for Antigravity and Codex projects.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::Value;
use sqlx::Row;
use sqlx::sqlite::SqliteConnectOptions;

use lokiro_core::{
    default_workspace_name_from_path, read_first_nonempty_json_str, workspace_path_key,
};

use crate::antigravity::{
    AntigravityProjectInfo, CODEX_PROJECT_ID_PREFIX, collect_paths_from_value,
    is_standalone_antigravity_project_id, merge_project_info, normalize_antigravity_project_path,
};

/// Default short TTL for in-memory local project discovery caching.
pub const DEFAULT_LOCAL_PROJECT_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(20);
const MAX_LOCAL_PROJECT_DISCOVERY_CACHE_ENTRIES: usize = 64;

/// Returns the effective TTL for local project discovery caching, respecting optional
/// `LOKIRO_PROJECT_DISCOVERY_CACHE_TTL_SECS` override (`0` disables caching).
pub fn local_project_discovery_cache_ttl() -> Duration {
    if let Ok(raw) = std::env::var("LOKIRO_PROJECT_DISCOVERY_CACHE_TTL_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return Duration::from_secs(secs);
    }
    DEFAULT_LOCAL_PROJECT_DISCOVERY_CACHE_TTL
}

type LocalDiscoveryCacheMap =
    HashMap<LocalProjectDiscoveryPaths, (Instant, Vec<AntigravityProjectInfo>)>;

fn local_project_discovery_cache() -> &'static tokio::sync::RwLock<LocalDiscoveryCacheMap> {
    static CACHE: OnceLock<tokio::sync::RwLock<LocalDiscoveryCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::RwLock::new(HashMap::new()))
}

/// Invalidates cached local project discovery entries (either for a specific `paths` key or all).
pub async fn invalidate_local_project_discovery_cache(paths: Option<&LocalProjectDiscoveryPaths>) {
    let mut guard = local_project_discovery_cache().write().await;
    if let Some(key) = paths {
        guard.remove(key);
    } else {
        guard.clear();
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct LocalProjectDiscoveryPaths {
    pub antigravity_projects_dirs: Vec<PathBuf>,
    pub antigravity_summaries_dbs: Vec<PathBuf>,
    pub codex_homes: Vec<PathBuf>,
}

fn resolve_home_dir() -> Option<PathBuf> {
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    if let (Ok(drive), Ok(path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH")) {
        let joined = format!("{}{}", drive.trim(), path.trim());
        if !joined.is_empty() {
            return Some(PathBuf::from(joined));
        }
    }
    None
}

fn push_unique_path(list: &mut Vec<PathBuf>, seen: &mut HashSet<String>, candidate: PathBuf) {
    let raw = candidate.to_string_lossy();
    let norm = normalize_antigravity_project_path(&raw);
    let key = workspace_path_key(&norm);
    if key.is_empty() || !seen.insert(key) {
        return;
    }
    list.push(candidate);
}

impl LocalProjectDiscoveryPaths {
    pub fn detect_from_env() -> Self {
        let home = resolve_home_dir();
        let mut antigravity_projects_dirs = Vec::new();
        let mut seen_ag_dirs = HashSet::new();
        let mut antigravity_summaries_dbs = Vec::new();
        let mut seen_ag_dbs = HashSet::new();
        let mut codex_homes = Vec::new();
        let mut seen_codex = HashSet::new();

        if let Ok(cfg_dir) = std::env::var("ANTIGRAVITY_CONFIG_DIR") {
            let trimmed = cfg_dir.trim();
            if !trimmed.is_empty() {
                push_unique_path(
                    &mut antigravity_projects_dirs,
                    &mut seen_ag_dirs,
                    PathBuf::from(trimmed).join("projects"),
                );
            }
        }
        if let Ok(app_dir) = std::env::var("ANTIGRAVITY_APP_DATA_DIR") {
            let trimmed = app_dir.trim();
            if !trimmed.is_empty() {
                let app_path = PathBuf::from(trimmed);
                if let Some(parent) = app_path.parent() {
                    push_unique_path(
                        &mut antigravity_projects_dirs,
                        &mut seen_ag_dirs,
                        parent.join("config").join("projects"),
                    );
                }
                push_unique_path(
                    &mut antigravity_projects_dirs,
                    &mut seen_ag_dirs,
                    app_path.join("projects"),
                );
                push_unique_path(
                    &mut antigravity_summaries_dbs,
                    &mut seen_ag_dbs,
                    app_path.join("conversation_summaries.db"),
                );
            }
        }
        if let Some(ref home_dir) = home {
            push_unique_path(
                &mut antigravity_projects_dirs,
                &mut seen_ag_dirs,
                home_dir.join(".gemini").join("config").join("projects"),
            );
            push_unique_path(
                &mut antigravity_summaries_dbs,
                &mut seen_ag_dbs,
                home_dir
                    .join(".gemini")
                    .join("antigravity")
                    .join("conversation_summaries.db"),
            );
        }

        if let Ok(codex_home) = std::env::var("CODEX_HOME") {
            let trimmed = codex_home.trim();
            if !trimmed.is_empty() {
                push_unique_path(&mut codex_homes, &mut seen_codex, PathBuf::from(trimmed));
            }
        }
        if let Some(ref home_dir) = home {
            push_unique_path(&mut codex_homes, &mut seen_codex, home_dir.join(".codex"));
        }

        Self {
            antigravity_projects_dirs,
            antigravity_summaries_dbs,
            codex_homes,
        }
    }

    /// Derives non-credential Antigravity config and app-data directories from the explicitly
    /// configured `antigravity_projects_dirs` and `antigravity_summaries_dbs` paths.
    ///
    /// Does not inspect process environment variables, keeping test runs isolated when callers
    /// construct custom paths or pass `None`.
    pub fn antigravity_config_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let mut seen = HashSet::new();
        for proj_dir in &self.antigravity_projects_dirs {
            let is_projects_leaf = proj_dir
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("projects"));
            if is_projects_leaf
                && let Some(parent) = proj_dir.parent()
                && !parent.as_os_str().is_empty()
            {
                push_unique_path(&mut dirs, &mut seen, parent.to_path_buf());
            } else {
                push_unique_path(&mut dirs, &mut seen, proj_dir.clone());
            }
        }
        for db_path in &self.antigravity_summaries_dbs {
            if let Some(parent) = db_path.parent()
                && !parent.as_os_str().is_empty()
            {
                push_unique_path(&mut dirs, &mut seen, parent.to_path_buf());
            }
        }
        dirs
    }

    /// Returns candidate non-credential Antigravity model catalog JSON file paths under
    /// [`Self::antigravity_config_dirs`]. Strictly excludes any OAuth, token, cookie, or
    /// credential files.
    pub fn antigravity_model_catalog_files(&self) -> Vec<PathBuf> {
        const NON_SECRET_MODEL_FILENAMES: &[&str] = &[
            "models.json",
            "model_catalog.json",
            "model_config.json",
            "cascade_model_config.json",
        ];
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        for dir in self.antigravity_config_dirs() {
            for filename in NON_SECRET_MODEL_FILENAMES {
                push_unique_path(&mut files, &mut seen, dir.join(filename));
            }
        }
        files
    }
}

fn is_internal_antigravity_worktree_path(norm: &str) -> bool {
    let lower = norm.to_ascii_lowercase();
    lower.contains("/.gemini/antigravity/worktrees/")
}

fn parse_workspace_uris_column(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        collect_paths_from_value(&val, &mut out);
    } else {
        let norm = normalize_antigravity_project_path(trimmed);
        if !norm.is_empty() {
            out.push(norm);
        }
    }
    out.into_iter()
        .filter(|p| !is_internal_antigravity_worktree_path(p))
        .collect()
}

fn parse_antigravity_config_project_file(path: &Path) -> Option<AntigravityProjectInfo> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let obj = val.as_object()?;
    let id = read_first_nonempty_json_str(&val, &["id", "projectId", "project_id"])
        .or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })?;
    if is_standalone_antigravity_project_id(&id) {
        return None;
    }

    let mut workspace_paths = Vec::new();
    collect_paths_from_value(&val, &mut workspace_paths);
    workspace_paths.retain(|p| !is_internal_antigravity_worktree_path(p));

    if obj.get("sidecar").is_some() && workspace_paths.is_empty() {
        return None;
    }

    let name = read_first_nonempty_json_str(&val, &["name", "displayName", "display_name", "title"])
        .or_else(|| {
            workspace_paths
                .first()
                .map(|p| default_workspace_name_from_path(p))
        })
        .unwrap_or_else(|| id.clone());

    Some(AntigravityProjectInfo {
        id,
        name,
        workspace_paths,
        provider: Some("antigravity".to_string()),
        source: Some("antigravity_config".to_string()),
        remote_host: None,
    })
}

async fn open_readonly_sqlite(db_path: &Path) -> Option<sqlx::SqlitePool> {
    if !tokio::fs::metadata(db_path)
        .await
        .is_ok_and(|meta| meta.is_file())
    {
        return None;
    }
    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(Duration::from_millis(500));
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect_with(opts)
        .await
        .ok()
}

fn scan_antigravity_config_dirs_sync(dirs: Vec<PathBuf>) -> Vec<AntigravityProjectInfo> {
    let mut parsed = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut json_files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            })
            .collect();
        json_files.sort();
        for file_path in json_files {
            if let Some(info) = parse_antigravity_config_project_file(&file_path) {
                parsed.push(info);
            }
        }
    }
    parsed
}

async fn scan_antigravity_summaries_dbs(db_paths: &[PathBuf]) -> Vec<AntigravityProjectInfo> {
    let mut parsed = Vec::new();
    for db_path in db_paths {
        let Some(pool) = open_readonly_sqlite(db_path).await else {
            continue;
        };
        let rows = sqlx::query(
            "SELECT project_id, workspace_uris, COUNT(*) AS cnt, MAX(last_modified_time) AS latest \
             FROM conversation_summaries \
             WHERE project_id IS NOT NULL AND project_id != '' AND project_id != 'outside-of-project' \
             GROUP BY project_id, workspace_uris \
             ORDER BY cnt DESC, latest DESC",
        )
        .fetch_all(&pool)
        .await;
        if let Ok(rows) = rows {
            for row in rows {
                let Ok(project_id) = row.try_get::<String, _>("project_id") else {
                    continue;
                };
                let pid = project_id.trim().to_string();
                if pid.is_empty() || is_standalone_antigravity_project_id(&pid) {
                    continue;
                }
                let raw_uris = row
                    .try_get::<String, _>("workspace_uris")
                    .unwrap_or_default();
                let workspace_paths = parse_workspace_uris_column(&raw_uris);
                if workspace_paths.is_empty() {
                    continue;
                }
                let name = workspace_paths
                    .first()
                    .map(|p| default_workspace_name_from_path(p))
                    .unwrap_or_else(|| pid.clone());
                parsed.push(AntigravityProjectInfo {
                    id: pid,
                    name,
                    workspace_paths,
                    provider: Some("antigravity".to_string()),
                    source: Some("antigravity_db".to_string()),
                    remote_host: None,
                });
            }
        }
        pool.close().await;
    }
    parsed
}

pub async fn discover_local_antigravity_projects(
    paths: &LocalProjectDiscoveryPaths,
) -> Vec<AntigravityProjectInfo> {
    let dirs = paths.antigravity_projects_dirs.clone();
    let config_fut = async move {
        tokio::task::spawn_blocking(move || scan_antigravity_config_dirs_sync(dirs))
            .await
            .unwrap_or_default()
    };
    let db_fut = scan_antigravity_summaries_dbs(&paths.antigravity_summaries_dbs);
    let (config_projects, db_projects) = tokio::join!(config_fut, db_fut);

    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut results: Vec<AntigravityProjectInfo> = Vec::new();
    for info in config_projects {
        merge_project_info(&mut by_id, &mut results, info);
    }
    for info in db_projects {
        merge_project_info(&mut by_id, &mut results, info);
    }

    results
}

fn is_yyyy_mm_dd(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

pub(crate) fn is_ephemeral_codex_path(norm: &str) -> bool {
    let lower = norm.trim_end_matches('/').to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    if lower.ends_with("/documents/codex")
        || lower.contains("/.gemini/antigravity/scratch")
        || lower.contains("/.gemini/antigravity/worktrees")
        || lower.contains("/appdata/local/programs/antigravity")
    {
        return true;
    }
    if let Some(pos) = lower.find("/documents/codex/") {
        let rest = &lower[pos + "/documents/codex/".len()..];
        let date_seg = rest.split('/').next().unwrap_or("");
        if is_yyyy_mm_dd(date_seg) {
            return true;
        }
    }
    false
}

fn unescape_toml_basic_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn parse_codex_config_toml_projects(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in content.lines() {
        let trimmed = line.trim();
        let Some(after_open) = trimmed.strip_prefix("[projects.") else {
            continue;
        };
        let extracted = if let Some(rest) = after_open.strip_prefix('\'') {
            rest.split('\'').next().map(ToString::to_string)
        } else if let Some(rest) = after_open.strip_prefix('"') {
            let mut end_idx = None;
            let mut escaped = false;
            for (idx, ch) in rest.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                    continue;
                }
                if ch == '"' {
                    end_idx = Some(idx);
                    break;
                }
            }
            end_idx.map(|idx| unescape_toml_basic_string(&rest[..idx]))
        } else {
            None
        };
        let Some(raw_path) = extracted else {
            continue;
        };
        let norm = normalize_antigravity_project_path(&raw_path);
        if norm.is_empty() || is_ephemeral_codex_path(&norm) {
            continue;
        }
        let key = workspace_path_key(&norm);
        if !key.is_empty() && seen.insert(key) {
            out.push(norm);
        }
    }
    out
}

fn find_state_sqlite_files(codex_home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(codex_home) else {
        return Vec::new();
    };
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(stem) = name.strip_prefix("state_").and_then(|s| s.strip_suffix(".sqlite"))
            && let Ok(num) = stem.parse::<u64>()
        {
            found.push((num, path));
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

fn codex_id(raw: &str) -> String {
    format!("{CODEX_PROJECT_ID_PREFIX}{}", raw.trim())
}

fn record_local_path_keys(
    path_keys_to_idx: &mut HashMap<String, usize>,
    idx: usize,
    paths: &[String],
) {
    for p in paths {
        let key = workspace_path_key(p);
        if !key.is_empty() {
            path_keys_to_idx.entry(key).or_insert(idx);
        }
    }
}

fn find_existing_codex_idx_by_paths(
    path_keys_to_idx: &HashMap<String, usize>,
    paths: &[String],
) -> Option<usize> {
    paths.iter().find_map(|p| {
        let key = workspace_path_key(p);
        (!key.is_empty())
            .then(|| path_keys_to_idx.get(&key).copied())
            .flatten()
    })
}

fn clean_remote_host(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("remote-ssh-discovered:")
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn insert_or_merge_codex_local(
    by_id: &mut HashMap<String, usize>,
    path_keys_to_idx: &mut HashMap<String, usize>,
    results: &mut Vec<AntigravityProjectInfo>,
    canonical_id: String,
    name: String,
    workspace_paths: Vec<String>,
    source: &str,
) {
    let existing_idx = by_id
        .get(&canonical_id)
        .copied()
        .or_else(|| find_existing_codex_idx_by_paths(path_keys_to_idx, &workspace_paths));
    if let Some(idx) = existing_idx {
        let existing = &mut results[idx];
        let existing_id = existing.id.clone();
        if existing.name == existing_id && !name.is_empty() {
            existing.name = name;
        }
        for p in &workspace_paths {
            let key = workspace_path_key(p);
            if !key.is_empty()
                && !existing
                    .workspace_paths
                    .iter()
                    .any(|cur| workspace_path_key(cur) == key)
            {
                existing.workspace_paths.push(p.clone());
            }
        }
        by_id.entry(canonical_id).or_insert(idx);
        record_local_path_keys(path_keys_to_idx, idx, &workspace_paths);
    } else {
        let idx = results.len();
        by_id.insert(canonical_id.clone(), idx);
        record_local_path_keys(path_keys_to_idx, idx, &workspace_paths);
        results.push(AntigravityProjectInfo {
            id: canonical_id,
            name,
            workspace_paths,
            provider: Some("codex".to_string()),
            source: Some(source.to_string()),
            remote_host: None,
        });
    }
}

struct CodexHomeFsSnapshot {
    sqlite_files: Vec<PathBuf>,
    global_state_raw: Option<String>,
    config_toml_raw: Option<String>,
}

fn scan_codex_homes_sync(codex_homes: Vec<PathBuf>) -> Vec<CodexHomeFsSnapshot> {
    let mut snapshots = Vec::new();
    for codex_home in codex_homes {
        if !codex_home.is_dir() {
            continue;
        }
        let sqlite_files = find_state_sqlite_files(&codex_home);
        let global_state_raw = std::fs::read_to_string(codex_home.join(".codex-global-state.json")).ok();
        let config_toml_raw = std::fs::read_to_string(codex_home.join("config.toml")).ok();
        snapshots.push(CodexHomeFsSnapshot {
            sqlite_files,
            global_state_raw,
            config_toml_raw,
        });
    }
    snapshots
}

pub async fn discover_local_codex_projects(
    paths: &LocalProjectDiscoveryPaths,
) -> Vec<AntigravityProjectInfo> {
    let codex_homes = paths.codex_homes.clone();
    let snapshots = tokio::task::spawn_blocking(move || scan_codex_homes_sync(codex_homes))
        .await
        .unwrap_or_default();

    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut path_keys_to_idx: HashMap<String, usize> = HashMap::new();
    let mut legacy_to_canonical: HashMap<String, String> = HashMap::new();
    let mut seen_remote: HashSet<(String, String)> = HashSet::new();
    let mut results: Vec<AntigravityProjectInfo> = Vec::new();

    for snapshot in snapshots {
        // 1. Read state_*.sqlite (highest version first)
        for db_path in snapshot.sqlite_files {
            let Some(pool) = open_readonly_sqlite(&db_path).await else {
                continue;
            };
            let has_tables = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('projects', 'project_roots')",
            )
            .fetch_one(&pool)
            .await
            .unwrap_or(0)
                == 2;
            if has_tables {
                if let Ok(key_rows) = sqlx::query("SELECT key, project_id FROM project_idempotency_keys")
                    .fetch_all(&pool)
                    .await
                {
                    for row in key_rows {
                        if let (Ok(k), Ok(pid)) = (
                            row.try_get::<String, _>("key"),
                            row.try_get::<String, _>("project_id"),
                        ) {
                            let kt = k.trim();
                            let pt = pid.trim();
                            if !kt.is_empty() && !pt.is_empty() {
                                legacy_to_canonical.insert(kt.to_string(), pt.to_string());
                            }
                        }
                    }
                }

                if let Ok(rows) = sqlx::query(
                    "SELECT p.id, p.name, pr.path \
                     FROM projects p \
                     LEFT JOIN project_roots pr ON p.id = pr.project_id \
                     ORDER BY p.position ASC, pr.position ASC",
                )
                .fetch_all(&pool)
                .await
                {
                    for row in rows {
                        let Ok(raw_id) = row.try_get::<String, _>("id") else {
                            continue;
                        };
                        let raw_id = raw_id.trim();
                        if raw_id.is_empty() {
                            continue;
                        }
                        let raw_name = row.try_get::<String, _>("name").unwrap_or_default();
                        let raw_path = row
                            .try_get::<Option<String>, _>("path")
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                        let norm_path = normalize_antigravity_project_path(&raw_path);
                        let workspace_paths = if norm_path.is_empty() || is_ephemeral_codex_path(&norm_path) {
                            Vec::new()
                        } else {
                            vec![norm_path]
                        };
                        let name = if raw_name.trim().is_empty() {
                            workspace_paths
                                .first()
                                .map(|p| default_workspace_name_from_path(p))
                                .unwrap_or_else(|| raw_id.to_string())
                        } else {
                            raw_name.trim().to_string()
                        };
                        insert_or_merge_codex_local(
                            &mut by_id,
                            &mut path_keys_to_idx,
                            &mut results,
                            codex_id(raw_id),
                            name,
                            workspace_paths,
                            "codex_sqlite",
                        );
                    }
                }
            }
            pool.close().await;
            break;
        }

        // 2. Parse .codex-global-state.json
        if let Some(raw_json) = snapshot.global_state_raw
            && let Ok(val) = serde_json::from_str::<Value>(raw_json.strip_prefix('\u{feff}').unwrap_or(&raw_json))
            && let Some(root_obj) = val.as_object()
        {
            if let Some(legacy_map_obj) = root_obj
                .get("app-server-project-id-by-legacy-project-id-by-host")
                .and_then(Value::as_object)
            {
                for host_entry in legacy_map_obj.values() {
                    if let Some(pairs) = host_entry.as_object() {
                        for (legacy_id, canonical_val) in pairs {
                            if let Some(canonical_id) = canonical_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                                legacy_to_canonical
                                    .entry(legacy_id.trim().to_string())
                                    .or_insert_with(|| canonical_id.to_string());
                            }
                        }
                    }
                }
            }

            if let Some(local_projects) = root_obj.get("local-projects").and_then(Value::as_object) {
                for (key_id, proj_val) in local_projects {
                    let raw_id = read_first_nonempty_json_str(proj_val, &["id"])
                        .unwrap_or_else(|| key_id.clone());
                    let canonical_raw_id = legacy_to_canonical
                        .get(&raw_id)
                        .cloned()
                        .unwrap_or_else(|| raw_id.clone());
                    let mut workspace_paths = Vec::new();
                    collect_paths_from_value(proj_val, &mut workspace_paths);
                    workspace_paths.retain(|p| !is_ephemeral_codex_path(p));
                    if workspace_paths.is_empty() {
                        continue;
                    }
                    let name = read_first_nonempty_json_str(proj_val, &["name", "label"])
                        .unwrap_or_else(|| default_workspace_name_from_path(&workspace_paths[0]));
                    insert_or_merge_codex_local(
                        &mut by_id,
                        &mut path_keys_to_idx,
                        &mut results,
                        codex_id(&canonical_raw_id),
                        name,
                        workspace_paths,
                        "codex_global_state",
                    );
                }
            }

            for (k, v) in root_obj {
                if (k.starts_with("electron-owner-value:electron-saved-workspace-roots:")
                    || k.starts_with("electron-owner-value:active-workspace-roots:")
                    || k == "electron-saved-workspace-roots"
                    || k == "active-workspace-roots")
                    && let Some(arr) = v.as_array()
                {
                    for item in arr {
                        let Some(raw_p) = item.as_str() else {
                            continue;
                        };
                        let norm = normalize_antigravity_project_path(raw_p);
                        if norm.is_empty() || is_ephemeral_codex_path(&norm) {
                            continue;
                        }
                        let key = workspace_path_key(&norm);
                        if key.is_empty() || path_keys_to_idx.contains_key(&key) {
                            continue;
                        }
                        let name = default_workspace_name_from_path(&norm);
                        insert_or_merge_codex_local(
                            &mut by_id,
                            &mut path_keys_to_idx,
                            &mut results,
                            codex_id(&format!("path:{norm}")),
                            name,
                            vec![norm],
                            "codex_workspace_root",
                        );
                    }
                }
            }

            if let Some(remote_projects) = root_obj.get("remote-projects").and_then(Value::as_array)
            {
                for item in remote_projects {
                    let Some(raw_id) = read_first_nonempty_json_str(item, &["id"]) else {
                        continue;
                    };
                    let Some(raw_remote_path) =
                        read_first_nonempty_json_str(item, &["remotePath", "remote_path", "path"])
                    else {
                        continue;
                    };
                    let remote_path = normalize_antigravity_project_path(&raw_remote_path);
                    if remote_path.is_empty() {
                        continue;
                    }
                    let host = read_first_nonempty_json_str(item, &["hostId", "host_id"])
                        .map(|h| clean_remote_host(&h))
                        .filter(|h| !h.is_empty())
                        .unwrap_or_else(|| "remote".to_string());
                    let dedup_key = (host.to_ascii_lowercase(), remote_path.clone());
                    if !seen_remote.insert(dedup_key) {
                        continue;
                    }
                    let name = read_first_nonempty_json_str(item, &["label", "name"])
                        .unwrap_or_else(|| default_workspace_name_from_path(&remote_path));
                    let cid = codex_id(&format!("remote:{raw_id}"));
                    if !by_id.contains_key(&cid) {
                        by_id.insert(cid.clone(), results.len());
                        results.push(AntigravityProjectInfo {
                            id: cid,
                            name,
                            workspace_paths: vec![remote_path],
                            provider: Some("codex".to_string()),
                            source: Some("codex_remote".to_string()),
                            remote_host: Some(host),
                        });
                    }
                }
            }
        }

        // 3. Parse config.toml [projects.'...']
        if let Some(toml_content) = snapshot.config_toml_raw {
            for norm in parse_codex_config_toml_projects(&toml_content) {
                let key = workspace_path_key(&norm);
                if key.is_empty() || path_keys_to_idx.contains_key(&key) {
                    continue;
                }
                let name = default_workspace_name_from_path(&norm);
                insert_or_merge_codex_local(
                    &mut by_id,
                    &mut path_keys_to_idx,
                    &mut results,
                    codex_id(&format!("path:{norm}")),
                    name,
                    vec![norm],
                    "codex_config",
                );
            }
        }
    }

    results
}

pub async fn discover_local_projects_with_options(
    paths: &LocalProjectDiscoveryPaths,
    force_refresh: bool,
) -> Vec<AntigravityProjectInfo> {
    let ttl = local_project_discovery_cache_ttl();
    if !force_refresh && !ttl.is_zero() {
        let guard = local_project_discovery_cache().read().await;
        if let Some((ts, cached)) = guard.get(paths)
            && ts.elapsed() < ttl
        {
            return cached.clone();
        }
    }

    let (mut projects, codex_projects) = tokio::join!(
        discover_local_antigravity_projects(paths),
        discover_local_codex_projects(paths),
    );
    let mut seen_ids: HashSet<String> = projects.iter().map(|p| p.id.clone()).collect();
    for cp in codex_projects {
        if seen_ids.insert(cp.id.clone()) {
            projects.push(cp);
        }
    }

    if !ttl.is_zero() {
        let mut guard = local_project_discovery_cache().write().await;
        if guard.len() >= MAX_LOCAL_PROJECT_DISCOVERY_CACHE_ENTRIES {
            guard.retain(|_, (ts, _)| ts.elapsed() < ttl);
            if guard.len() >= MAX_LOCAL_PROJECT_DISCOVERY_CACHE_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(paths.clone(), (Instant::now(), projects.clone()));
    }

    projects
}

pub async fn discover_local_projects(
    paths: &LocalProjectDiscoveryPaths,
) -> Vec<AntigravityProjectInfo> {
    discover_local_projects_with_options(paths, false).await
}
