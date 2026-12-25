//! Local filesystem and SQLite discovery for Antigravity and Codex projects.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;
use sqlx::Row;
use sqlx::sqlite::SqliteConnectOptions;

use lokiro_core::{default_workspace_name_from_path, read_first_nonempty_json_str, workspace_path_key};

use crate::antigravity::{
    AntigravityProjectInfo, CODEX_PROJECT_ID_PREFIX, collect_paths_from_value,
    is_standalone_antigravity_project_id, merge_project_info, normalize_antigravity_project_path,
};
use crate::{TtlCache, env_nonempty, non_empty_trimmed};

pub const DEFAULT_LOCAL_PROJECT_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(20);

/// Effective TTL for local project discovery caching (`LOKIRO_PROJECT_DISCOVERY_CACHE_TTL_SECS`, `0` disables).
pub fn local_project_discovery_cache_ttl() -> Duration {
    env_nonempty("LOKIRO_PROJECT_DISCOVERY_CACHE_TTL_SECS")
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_LOCAL_PROJECT_DISCOVERY_CACHE_TTL)
}

fn discovery_cache() -> &'static TtlCache<LocalProjectDiscoveryPaths, Vec<AntigravityProjectInfo>> {
    static CACHE: OnceLock<TtlCache<LocalProjectDiscoveryPaths, Vec<AntigravityProjectInfo>>> = OnceLock::new();
    CACHE.get_or_init(|| TtlCache::new(64))
}

/// Invalidates cached local project discovery entries (for a specific `paths` key or all).
pub async fn invalidate_local_project_discovery_cache(paths: Option<&LocalProjectDiscoveryPaths>) {
    match paths {
        Some(key) => discovery_cache().remove(key),
        None => discovery_cache().clear(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct LocalProjectDiscoveryPaths {
    pub antigravity_projects_dirs: Vec<PathBuf>,
    pub antigravity_summaries_dbs: Vec<PathBuf>,
    pub codex_homes: Vec<PathBuf>,
}

fn resolve_home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .find_map(env_nonempty)
        .or_else(|| {
            let (Ok(d), Ok(p)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH")) else { return None; };
            let joined = format!("{}{}", d.trim(), p.trim());
            (!joined.is_empty()).then_some(joined)
        })
        .map(PathBuf::from)
}

#[derive(Default)]
struct UniquePaths { list: Vec<PathBuf>, seen: HashSet<String> }

impl UniquePaths {
    fn push(&mut self, candidate: PathBuf) {
        let key = workspace_path_key(&normalize_antigravity_project_path(&candidate.to_string_lossy()));
        if !key.is_empty() && self.seen.insert(key) { self.list.push(candidate); }
    }
}

impl LocalProjectDiscoveryPaths {
    pub fn detect_from_env() -> Self {
        let home = resolve_home_dir();
        let (mut ag_dirs, mut ag_dbs, mut codex_homes) = (UniquePaths::default(), UniquePaths::default(), UniquePaths::default());

        if let Some(cfg) = env_nonempty("ANTIGRAVITY_CONFIG_DIR") { ag_dirs.push(PathBuf::from(cfg).join("projects")); }
        if let Some(app) = env_nonempty("ANTIGRAVITY_APP_DATA_DIR") {
            let p = PathBuf::from(app);
            if let Some(parent) = p.parent() { ag_dirs.push(parent.join("config").join("projects")); }
            ag_dirs.push(p.join("projects"));
            ag_dbs.push(p.join("conversation_summaries.db"));
        }
        if let Some(ref h) = home {
            ag_dirs.push(h.join(".gemini").join("config").join("projects"));
            ag_dbs.push(h.join(".gemini").join("antigravity").join("conversation_summaries.db"));
        }
        if let Some(ch) = env_nonempty("CODEX_HOME") { codex_homes.push(PathBuf::from(ch)); }
        if let Some(ref h) = home { codex_homes.push(h.join(".codex")); }

        Self { antigravity_projects_dirs: ag_dirs.list, antigravity_summaries_dbs: ag_dbs.list, codex_homes: codex_homes.list }
    }

    /// Derives non-credential Antigravity config and app-data directories from the explicitly
    /// configured `antigravity_projects_dirs` and `antigravity_summaries_dbs` paths.
    ///
    /// Does not inspect process environment variables, keeping test runs isolated when callers
    /// construct custom paths or pass `None`.
    pub fn antigravity_config_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = UniquePaths::default();
        for proj_dir in &self.antigravity_projects_dirs {
            let is_projects_leaf = proj_dir
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("projects"));
            if is_projects_leaf
                && let Some(parent) = proj_dir.parent()
                && !parent.as_os_str().is_empty()
            {
                dirs.push(parent.to_path_buf());
            } else {
                dirs.push(proj_dir.clone());
            }
        }
        for db_path in &self.antigravity_summaries_dbs {
            if let Some(parent) = db_path.parent()
                && !parent.as_os_str().is_empty()
            {
                dirs.push(parent.to_path_buf());
            }
        }
        dirs.list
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
        let mut files = UniquePaths::default();
        for dir in self.antigravity_config_dirs() {
            for filename in NON_SECRET_MODEL_FILENAMES {
                files.push(dir.join(filename));
            }
        }
        files.list
    }
}

fn parse_json_strip_bom(raw: &str) -> Option<Value> {
    serde_json::from_str(raw.strip_prefix('\u{feff}').unwrap_or(raw)).ok()
}

fn mk_project(
    id: String, name: String, workspace_paths: Vec<String>, provider: &str, source: &str, remote_host: Option<String>,
) -> AntigravityProjectInfo {
    AntigravityProjectInfo {
        id, name, workspace_paths,
        provider: Some(provider.into()), source: Some(source.into()), remote_host,
    }
}

fn is_internal_antigravity_worktree_path(norm: &str) -> bool {
    norm.to_ascii_lowercase().contains("/.gemini/antigravity/worktrees/")
}

fn parse_workspace_uris_column(raw: &str) -> Vec<String> {
    let Some(trimmed) = non_empty_trimmed(raw) else { return Vec::new(); };
    let mut out = Vec::new();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        collect_paths_from_value(&val, &mut out);
    } else {
        let norm = normalize_antigravity_project_path(trimmed);
        if !norm.is_empty() { out.push(norm); }
    }
    out.into_iter().filter(|p| !is_internal_antigravity_worktree_path(p)).collect()
}

fn parse_antigravity_config_project_file(path: &Path) -> Option<AntigravityProjectInfo> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val = parse_json_strip_bom(&raw)?;
    let obj = val.as_object()?;
    let id = read_first_nonempty_json_str(&val, &["id", "projectId", "project_id"])
        .or_else(|| path.file_stem().and_then(std::ffi::OsStr::to_str).and_then(non_empty_trimmed).map(ToString::to_string))?;
    if is_standalone_antigravity_project_id(&id) { return None; }

    let mut workspace_paths = Vec::new();
    collect_paths_from_value(&val, &mut workspace_paths);
    workspace_paths.retain(|p| !is_internal_antigravity_worktree_path(p));
    if obj.contains_key("sidecar") && workspace_paths.is_empty() { return None; }

    let name = read_first_nonempty_json_str(&val, &["name", "displayName", "display_name", "title"])
        .or_else(|| workspace_paths.first().map(|p| default_workspace_name_from_path(p)))
        .unwrap_or_else(|| id.clone());
    Some(mk_project(id, name, workspace_paths, "antigravity", "antigravity_config", None))
}

async fn open_readonly_sqlite(db_path: &Path) -> Option<sqlx::SqlitePool> {
    if !tokio::fs::metadata(db_path).await.is_ok_and(|m| m.is_file()) { return None; }
    let opts = SqliteConnectOptions::new()
        .filename(db_path).read_only(true).create_if_missing(false).busy_timeout(Duration::from_millis(500));
    sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).acquire_timeout(Duration::from_secs(2)).connect_with(opts).await.ok()
}

fn scan_antigravity_config_dirs_sync(dirs: Vec<PathBuf>) -> Vec<AntigravityProjectInfo> {
    let mut parsed = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue; };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(std::ffi::OsStr::to_str).is_some_and(|e| e.eq_ignore_ascii_case("json")))
            .collect();
        files.sort();
        parsed.extend(files.iter().filter_map(|p| parse_antigravity_config_project_file(p)));
    }
    parsed
}

async fn scan_antigravity_summaries_dbs(db_paths: &[PathBuf]) -> Vec<AntigravityProjectInfo> {
    let mut parsed = Vec::new();
    for db_path in db_paths {
        let Some(pool) = open_readonly_sqlite(db_path).await else { continue; };
        let query = "SELECT project_id, workspace_uris, COUNT(*) AS cnt, MAX(last_modified_time) AS latest \
                     FROM conversation_summaries \
                     WHERE project_id IS NOT NULL AND project_id != '' AND project_id != 'outside-of-project' \
                     GROUP BY project_id, workspace_uris ORDER BY cnt DESC, latest DESC";
        if let Ok(rows) = sqlx::query(query).fetch_all(&pool).await {
            for row in rows {
                let Ok(raw_id) = row.try_get::<String, _>("project_id") else { continue; };
                let Some(pid) = non_empty_trimmed(&raw_id).filter(|p| !is_standalone_antigravity_project_id(p)) else { continue; };
                let workspace_paths = parse_workspace_uris_column(&row.try_get::<String, _>("workspace_uris").unwrap_or_default());
                if workspace_paths.is_empty() { continue; }
                let name = default_workspace_name_from_path(&workspace_paths[0]);
                parsed.push(mk_project(pid.to_string(), name, workspace_paths, "antigravity", "antigravity_db", None));
            }
        }
        pool.close().await;
    }
    parsed
}

pub async fn discover_local_antigravity_projects(paths: &LocalProjectDiscoveryPaths) -> Vec<AntigravityProjectInfo> {
    let dirs = paths.antigravity_projects_dirs.clone();
    let config_fut = async move { tokio::task::spawn_blocking(move || scan_antigravity_config_dirs_sync(dirs)).await.unwrap_or_default() };
    let (config_projects, db_projects) = tokio::join!(config_fut, scan_antigravity_summaries_dbs(&paths.antigravity_summaries_dbs));

    let (mut by_id, mut results) = (HashMap::new(), Vec::new());
    for info in config_projects.into_iter().chain(db_projects) {
        merge_project_info(&mut by_id, &mut results, info);
    }
    results
}

fn is_yyyy_mm_dd(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-'
        && b[0..4].iter().chain(&b[5..7]).chain(&b[8..10]).all(u8::is_ascii_digit)
}

pub(crate) fn is_ephemeral_codex_path(norm: &str) -> bool {
    let lower = norm.trim_end_matches('/').to_ascii_lowercase();
    if lower.is_empty()
        || lower.ends_with("/documents/codex")
        || lower.contains("/.gemini/antigravity/scratch")
        || lower.contains("/.gemini/antigravity/worktrees")
        || lower.contains("/appdata/local/programs/antigravity")
    {
        return true;
    }
    lower.find("/documents/codex/").is_some_and(|pos| {
        let seg = lower[pos + "/documents/codex/".len()..].split('/').next().unwrap_or("");
        is_yyyy_mm_dd(seg)
    })
}

fn parse_toml_basic_str(rest: &str) -> Option<String> {
    let (mut out, mut chars) = (String::with_capacity(rest.len()), rest.chars());
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '\\' => out.push('\\'), '"' => out.push('"'), 'n' => out.push('\n'),
                'r' => out.push('\r'), 't' => out.push('\t'),
                other => { out.push('\\'); out.push(other); }
            },
            _ => out.push(ch),
        }
    }
    None
}

pub fn parse_codex_config_toml_projects(content: &str) -> Vec<String> {
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for line in content.lines() {
        let Some(after) = line.trim().strip_prefix("[projects.") else { continue; };
        let extracted = if let Some(rest) = after.strip_prefix('\'') {
            rest.split('\'').next().map(ToString::to_string)
        } else if let Some(rest) = after.strip_prefix('"') {
            parse_toml_basic_str(rest)
        } else {
            None
        };
        let Some(raw) = extracted else { continue; };
        let norm = normalize_antigravity_project_path(&raw);
        let key = workspace_path_key(&norm);
        if !norm.is_empty() && !is_ephemeral_codex_path(&norm) && !key.is_empty() && seen.insert(key) {
            out.push(norm);
        }
    }
    out
}

fn find_state_sqlite_files(codex_home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(codex_home) else { return Vec::new(); };
    let mut found: Vec<(u64, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter_map(|p| {
            let num = p.file_name()?.to_str()?.strip_prefix("state_")?.strip_suffix(".sqlite")?.parse::<u64>().ok()?;
            Some((num, p))
        })
        .collect();
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

fn codex_id(raw: &str) -> String { format!("{CODEX_PROJECT_ID_PREFIX}{}", raw.trim()) }

#[derive(Default)]
struct CodexCollector {
    by_id: HashMap<String, usize>,
    by_path: HashMap<String, usize>,
    legacy_to_canonical: HashMap<String, String>,
    seen_remote: HashSet<(String, String)>,
    results: Vec<AntigravityProjectInfo>,
}

impl CodexCollector {
    fn record_path_keys(&mut self, idx: usize, paths: &[String]) {
        for p in paths {
            let key = workspace_path_key(p);
            if !key.is_empty() { self.by_path.entry(key).or_insert(idx); }
        }
    }

    fn insert_local(&mut self, canonical_id: String, name: String, paths: Vec<String>, source: &str) {
        let existing_idx = self.by_id.get(&canonical_id).copied().or_else(|| {
            paths.iter().find_map(|p| {
                let key = workspace_path_key(p);
                (!key.is_empty()).then(|| self.by_path.get(&key).copied()).flatten()
            })
        });
        if let Some(idx) = existing_idx {
            let existing = &mut self.results[idx];
            if existing.name == existing.id && !name.is_empty() { existing.name = name; }
            for p in &paths {
                let key = workspace_path_key(p);
                if !key.is_empty() && !existing.workspace_paths.iter().any(|cur| workspace_path_key(cur) == key) {
                    existing.workspace_paths.push(p.clone());
                }
            }
            self.by_id.entry(canonical_id).or_insert(idx);
            self.record_path_keys(idx, &paths);
        } else {
            let idx = self.results.len();
            self.by_id.insert(canonical_id.clone(), idx);
            self.record_path_keys(idx, &paths);
            self.results.push(mk_project(canonical_id, name, paths, "codex", source, None));
        }
    }

    fn insert_path_fallback(&mut self, raw: &str, source: &str) {
        let norm = normalize_antigravity_project_path(raw);
        let key = workspace_path_key(&norm);
        if norm.is_empty() || is_ephemeral_codex_path(&norm) || key.is_empty() || self.by_path.contains_key(&key) {
            return;
        }
        let name = default_workspace_name_from_path(&norm);
        self.insert_local(codex_id(&format!("path:{norm}")), name, vec![norm], source);
    }

    async fn ingest_sqlite(&mut self, pool: &sqlx::SqlitePool) {
        let has_tables = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('projects', 'project_roots')",
        ).fetch_one(pool).await.unwrap_or(0) == 2;
        if !has_tables { return; }

        if let Ok(key_rows) = sqlx::query("SELECT key, project_id FROM project_idempotency_keys").fetch_all(pool).await {
            for row in key_rows {
                if let (Ok(k), Ok(pid)) = (row.try_get::<String, _>("key"), row.try_get::<String, _>("project_id"))
                    && let (Some(kt), Some(pt)) = (non_empty_trimmed(&k), non_empty_trimmed(&pid))
                {
                    self.legacy_to_canonical.insert(kt.to_string(), pt.to_string());
                }
            }
        }
        let sql = "SELECT p.id, p.name, pr.path FROM projects p LEFT JOIN project_roots pr ON p.id = pr.project_id ORDER BY p.position ASC, pr.position ASC";
        if let Ok(rows) = sqlx::query(sql).fetch_all(pool).await {
            for row in rows {
                let Ok(raw_id_s) = row.try_get::<String, _>("id") else { continue; };
                let Some(raw_id) = non_empty_trimmed(&raw_id_s) else { continue; };
                let raw_name = row.try_get::<String, _>("name").unwrap_or_default();
                let raw_path = row.try_get::<Option<String>, _>("path").ok().flatten().unwrap_or_default();
                let norm = normalize_antigravity_project_path(&raw_path);
                let paths = if norm.is_empty() || is_ephemeral_codex_path(&norm) { Vec::new() } else { vec![norm] };
                let name = non_empty_trimmed(&raw_name)
                    .map(ToString::to_string)
                    .or_else(|| paths.first().map(|p| default_workspace_name_from_path(p)))
                    .unwrap_or_else(|| raw_id.to_string());
                self.insert_local(codex_id(raw_id), name, paths, "codex_sqlite");
            }
        }
    }

    fn ingest_global_state(&mut self, raw_json: &str) {
        let Some(val) = parse_json_strip_bom(raw_json) else { return; };
        let Some(root) = val.as_object() else { return; };

        if let Some(legacy_hosts) = root.get("app-server-project-id-by-legacy-project-id-by-host").and_then(Value::as_object) {
            for pairs in legacy_hosts.values().filter_map(Value::as_object) {
                for (legacy_id, canon) in pairs {
                    if let Some(cid) = canon.as_str().and_then(non_empty_trimmed) {
                        self.legacy_to_canonical.entry(legacy_id.trim().to_string()).or_insert_with(|| cid.to_string());
                    }
                }
            }
        }
        if let Some(local_projects) = root.get("local-projects").and_then(Value::as_object) {
            for (key_id, proj_val) in local_projects {
                let raw_id = read_first_nonempty_json_str(proj_val, &["id"]).unwrap_or_else(|| key_id.clone());
                let canon_id = self.legacy_to_canonical.get(&raw_id).cloned().unwrap_or(raw_id);
                let mut paths = Vec::new();
                collect_paths_from_value(proj_val, &mut paths);
                paths.retain(|p| !is_ephemeral_codex_path(p));
                if paths.is_empty() { continue; }
                let name = read_first_nonempty_json_str(proj_val, &["name", "label"])
                    .unwrap_or_else(|| default_workspace_name_from_path(&paths[0]));
                self.insert_local(codex_id(&canon_id), name, paths, "codex_global_state");
            }
        }
        for (k, v) in root {
            let is_roots_key = k.starts_with("electron-owner-value:electron-saved-workspace-roots:")
                || k.starts_with("electron-owner-value:active-workspace-roots:")
                || matches!(k.as_str(), "electron-saved-workspace-roots" | "active-workspace-roots");
            if is_roots_key && let Some(arr) = v.as_array() {
                for raw_p in arr.iter().filter_map(Value::as_str) {
                    self.insert_path_fallback(raw_p, "codex_workspace_root");
                }
            }
        }
        if let Some(remotes) = root.get("remote-projects").and_then(Value::as_array) {
            for item in remotes {
                let Some(raw_id) = read_first_nonempty_json_str(item, &["id"]) else { continue; };
                let Some(raw_path) = read_first_nonempty_json_str(item, &["remotePath", "remote_path", "path"]) else { continue; };
                let remote_path = normalize_antigravity_project_path(&raw_path);
                if remote_path.is_empty() { continue; }
                let host = read_first_nonempty_json_str(item, &["hostId", "host_id"])
                    .and_then(|h| non_empty_trimmed(h.strip_prefix("remote-ssh-discovered:").unwrap_or(&h)).map(ToString::to_string))
                    .unwrap_or_else(|| "remote".into());
                if !self.seen_remote.insert((host.to_ascii_lowercase(), remote_path.clone())) { continue; }
                let name = read_first_nonempty_json_str(item, &["label", "name"])
                    .unwrap_or_else(|| default_workspace_name_from_path(&remote_path));
                let cid = codex_id(&format!("remote:{raw_id}"));
                if let Entry::Vacant(e) = self.by_id.entry(cid.clone()) {
                    e.insert(self.results.len());
                    self.results.push(mk_project(cid, name, vec![remote_path], "codex", "codex_remote", Some(host)));
                }
            }
        }
    }
}

struct CodexHomeSnapshot { sqlite_files: Vec<PathBuf>, global_state_raw: Option<String>, config_toml_raw: Option<String> }

fn scan_codex_homes_sync(codex_homes: Vec<PathBuf>) -> Vec<CodexHomeSnapshot> {
    codex_homes.into_iter().filter(|h| h.is_dir()).map(|home| CodexHomeSnapshot {
        sqlite_files: find_state_sqlite_files(&home),
        global_state_raw: std::fs::read_to_string(home.join(".codex-global-state.json")).ok(),
        config_toml_raw: std::fs::read_to_string(home.join("config.toml")).ok(),
    }).collect()
}

pub async fn discover_local_codex_projects(paths: &LocalProjectDiscoveryPaths) -> Vec<AntigravityProjectInfo> {
    let homes = paths.codex_homes.clone();
    let snapshots = tokio::task::spawn_blocking(move || scan_codex_homes_sync(homes)).await.unwrap_or_default();
    let mut collector = CodexCollector::default();
    for snap in snapshots {
        for db_path in snap.sqlite_files {
            if let Some(pool) = open_readonly_sqlite(&db_path).await {
                collector.ingest_sqlite(&pool).await;
                pool.close().await;
                break;
            }
        }
        if let Some(raw_json) = snap.global_state_raw { collector.ingest_global_state(&raw_json); }
        if let Some(toml_raw) = snap.config_toml_raw {
            for norm in parse_codex_config_toml_projects(&toml_raw) {
                collector.insert_path_fallback(&norm, "codex_config");
            }
        }
    }
    collector.results
}

pub async fn discover_local_projects_with_options(
    paths: &LocalProjectDiscoveryPaths, force_refresh: bool,
) -> Vec<AntigravityProjectInfo> {
    let ttl = local_project_discovery_cache_ttl();
    if !force_refresh && let Some(cached) = discovery_cache().get(paths, ttl) {
        return cached;
    }
    let (mut projects, codex_projects) = tokio::join!(
        discover_local_antigravity_projects(paths),
        discover_local_codex_projects(paths),
    );
    let mut seen_ids: HashSet<String> = projects.iter().map(|p| p.id.clone()).collect();
    for cp in codex_projects {
        if seen_ids.insert(cp.id.clone()) { projects.push(cp); }
    }
    discovery_cache().insert(paths.clone(), projects.clone(), ttl);
    projects
}

pub async fn discover_local_projects(paths: &LocalProjectDiscoveryPaths) -> Vec<AntigravityProjectInfo> {
    discover_local_projects_with_options(paths, false).await
}
