use super::*;

use lokiro_core::{RunStatus, WorkflowRun};
use lokiro_runtime::{ManagedWorktreeEntry, PruneWorktreesReport};

pub(super) async fn persist_pending_worktree_merge(store: &lokiro_store::Store, item: &PendingWorktreeMerge) -> LokiroResult<()> {
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
        run_id: item.run_id.clone(), task_id: item.task_id.clone(), repo_root: item.worktree.repo_root.to_string_lossy().to_string(),
        worktree_path: item.worktree.worktree_path.to_string_lossy().to_string(), branch: item.worktree.branch.clone(), target_branch: item.target_branch.clone(), created_at: Utc::now(),
    }).await
}

pub(super) fn record_to_pending_merge(rec: PendingWorktreeMergeRecord) -> PendingWorktreeMerge {
    PendingWorktreeMerge {
        worktree: WorktreeInfo { repo_root: PathBuf::from(rec.repo_root), worktree_path: PathBuf::from(rec.worktree_path), branch: rec.branch, base_ref: rec.target_branch.clone() },
        target_branch: rec.target_branch, run_id: rec.run_id, task_id: rec.task_id,
    }
}

pub(super) async fn peek_pending_worktree_merge_item(store: &lokiro_store::Store, run_id: &str, task_id: &str) -> Option<PendingWorktreeMerge> {
    store.get_pending_worktree_merge(run_id, task_id).await.ok().flatten().map(record_to_pending_merge)
}

pub(super) async fn take_pending_worktree_merge_item(store: &lokiro_store::Store, run_id: &str, task_id: &str) -> Option<PendingWorktreeMerge> {
    store.take_pending_worktree_merge(run_id, task_id).await.ok().flatten().map(record_to_pending_merge)
}

pub(super) async fn take_all_pending_worktree_merges_items(store: &lokiro_store::Store, run_id: &str) -> Vec<PendingWorktreeMerge> {
    store.take_all_pending_worktree_merges_for_run(run_id).await.unwrap_or_default().into_iter().map(record_to_pending_merge).collect()
}

pub(super) async fn checkpoint_run_pending_worktrees(state: &AppState, run_id: &str, reason: &str) {
    let items: Vec<PendingWorktreeMerge> = state.store.list_pending_worktree_merges_for_run(run_id).await.unwrap_or_default().into_iter().map(record_to_pending_merge).collect();
    for item in items {
        let title = state.store.get_task(&item.task_id).await.map(|t| t.title).unwrap_or_else(|_| item.task_id.clone());
        let _ = checkpoint_or_cleanup_worktree(state, &item, &title, reason).await;
    }
}

/// Protection classification for a Lokiro-managed worktree or branch in a workspace.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeProtectionStatus { ActiveRun, PendingCheckpoint, Stale }

/// Enriched view of a Lokiro-managed worktree/branch annotated with workspace protection state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceWorktreeInfo {
    #[serde(flatten)] pub entry: ManagedWorktreeEntry,
    pub status: WorktreeProtectionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub reason: Option<String>,
}

/// Complete inventory of managed worktrees, orphaned branches, and stale empty run directories in a workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceWorktreesInventory {
    pub workspace_id: String,
    pub repo_root: PathBuf,
    pub worktrees: Vec<WorkspaceWorktreeInfo>,
    pub empty_run_dirs: Vec<PathBuf>,
    pub active_run_count: usize,
    pub pending_checkpoint_count: usize,
    pub stale_count: usize,
}

#[derive(Default)]
struct ProtectionTier {
    paths: HashSet<PathBuf>,
    path_keys: HashSet<String>,
    branches: HashSet<String>,
    meta_by_path: HashMap<String, (String, Option<String>, String)>,
    meta_by_branch: HashMap<String, (String, Option<String>, String)>,
}

impl ProtectionTier {
    async fn insert_path(&mut self, path: PathBuf, run_id: &str, task_id: Option<&str>, reason: &str) {
        for k in gc_candidate_path_keys(&path).await {
            self.path_keys.insert(k.clone());
            self.meta_by_path.entry(k).or_insert_with(|| (run_id.to_string(), task_id.map(ToString::to_string), reason.to_string()));
        }
        self.paths.insert(path);
    }

    fn insert_branch(&mut self, branch: &str, run_id: &str, task_id: Option<&str>, reason: &str) {
        if let Some(norm) = normalize_branch_name(branch) {
            self.branches.insert(norm.clone());
            self.meta_by_branch.entry(norm).or_insert_with(|| (run_id.to_string(), task_id.map(ToString::to_string), reason.to_string()));
        }
    }

    async fn protect_entry(&mut self, worktree_path: &str, branch: &str, run_id: &str, task_id: Option<&str>, reason: &str) {
        let trimmed = worktree_path.trim();
        if !trimmed.is_empty() { self.insert_path(PathBuf::from(trimmed), run_id, task_id, reason).await; }
        self.insert_branch(branch, run_id, task_id, reason);
    }

    fn match_meta(&self, branch: Option<&str>, path_keys: &[String]) -> Option<(String, Option<String>, String)> {
        if let Some(b) = branch && let Some(meta) = self.meta_by_branch.get(b) { return Some(meta.clone()); }
        path_keys.iter().find_map(|k| self.meta_by_path.get(k).cloned())
    }
}

#[derive(Default)]
struct WorkspaceWorktreeProtection {
    all_runs_by_short: HashMap<String, WorkflowRun>,
    active_run_shorts: HashMap<String, (String, String)>,
    active: ProtectionTier,
    checkpoint: ProtectionTier,
    checkpoint_records: Vec<PendingWorktreeMergeRecord>,
}

fn is_non_terminal_run_status(status: RunStatus) -> bool {
    matches!(status, RunStatus::Pending | RunStatus::Running | RunStatus::WaitingApproval | RunStatus::Paused)
}

fn resolve_workspace_repo_root(raw_root: &str) -> PathBuf {
    let resolved = crate::workspace_path::resolve_local_workspace_root_path(raw_root);
    if resolved.is_empty() { PathBuf::from(raw_root) } else { PathBuf::from(resolved) }
}

fn normalize_branch_name(raw: &str) -> Option<String> {
    let stripped = raw.trim().strip_prefix("refs/heads/").unwrap_or(raw.trim());
    (!stripped.is_empty()).then(|| stripped.to_string())
}

fn gc_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    let cleaned = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    #[cfg(not(windows))]
    let cleaned = raw.as_ref();
    let mut s = cleaned.replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        if s.len() == 3 && s.as_bytes()[1] == b':' { break; }
        s.pop();
    }
    #[cfg(windows)]
    { s = s.to_lowercase(); }
    s
}

async fn gc_candidate_path_keys(path: &Path) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    let lexical = gc_path_key(path);
    if !lexical.is_empty() { out.push(lexical); }
    if let Ok(canon) = tokio::fs::canonicalize(path).await {
        let canon_key = gc_path_key(&canon);
        if !canon_key.is_empty() && !out.contains(&canon_key) { out.push(canon_key); }
    }
    out
}

fn path_matches_any_key(keys: &[String], protected_keys: &HashSet<String>) -> bool {
    keys.iter().any(|k| protected_keys.contains(k) || protected_keys.iter().any(|pk| k.starts_with(pk.as_str()) && k.as_bytes().get(pk.len()) == Some(&b'/')))
}

async fn collect_workspace_protection(state: &AppState, workspace_id: &str, repo_root: &Path) -> LokiroResult<WorkspaceWorktreeProtection> {
    let mut prot = WorkspaceWorktreeProtection::default();
    let worktrees_root = repo_root.join(".lokiro").join("worktrees");
    let runs = state.store.list_runs(workspace_id).await?;
    let (mut ws_run_ids, mut active_run_ids) = (HashSet::with_capacity(runs.len()), HashSet::new());

    for run in runs {
        ws_run_ids.insert(run.id.clone());
        let run_short = short_id(&run.id);
        prot.all_runs_by_short.entry(run_short.clone()).or_insert_with(|| run.clone());
        if is_non_terminal_run_status(run.status) {
            active_run_ids.insert(run.id.clone());
            let reason = format!("active workflow run ({})", run.status.as_str());
            prot.active_run_shorts.entry(run_short.clone()).or_insert_with(|| (run.id.clone(), reason.clone()));
            prot.active.insert_path(worktrees_root.join(&run_short), &run.id, None, &reason).await;
            if let Ok(steps) = state.store.list_run_steps(&run.id).await {
                for step in steps {
                    let branch = format!("lokiro/{run_short}/{}", short_id(&step.task_id));
                    prot.active.protect_entry(step.worktree_path.as_deref().unwrap_or(""), &branch, &run.id, Some(&step.task_id), &reason).await;
                }
            }
        }
    }

    let live_run_ids: Vec<String> = state.active_runs.read().await.iter().filter(|(rid, h)| !h.is_finished() && ws_run_ids.contains(*rid)).map(|(rid, _)| rid.clone()).collect();
    for rid in live_run_ids {
        active_run_ids.insert(rid.clone());
        let run_short = short_id(&rid);
        prot.active_run_shorts.entry(run_short.clone()).or_insert_with(|| (rid.clone(), "active orchestrator run worker".into()));
        prot.active.insert_path(worktrees_root.join(&run_short), &rid, None, "active orchestrator run worker").await;
    }

    let in_flight_snapshot: Vec<(String, String)> = state.in_flight_steps.lock().await.iter().cloned().collect();
    for (rid, tid) in in_flight_snapshot {
        let in_ws = ws_run_ids.contains(&rid) || state.store.get_run(&rid).await.is_ok_and(|r| r.workspace_id == workspace_id);
        if !in_ws { continue; }
        active_run_ids.insert(rid.clone());
        let (run_short, task_short, reason) = (short_id(&rid), short_id(&tid), "in-flight step worker");
        prot.active_run_shorts.entry(run_short.clone()).or_insert_with(|| (rid.clone(), reason.into()));
        prot.active.insert_path(worktrees_root.join(&run_short), &rid, None, reason).await;
        prot.active.insert_path(worktrees_root.join(&run_short).join(&task_short), &rid, Some(&tid), reason).await;
        prot.active.insert_branch(&format!("lokiro/{run_short}/{task_short}"), &rid, Some(&tid), reason);
    }

    let conflict_keys: Vec<String> = state.in_flight_conflicts.lock().await.iter().cloned().collect();
    for key in conflict_keys {
        let Some((rid, tid)) = key.split_once(':') else { continue; };
        if !ws_run_ids.contains(rid) { continue; }
        active_run_ids.insert(rid.to_string());
        let (run_short, task_short, reason) = (short_id(rid), short_id(tid), "in-flight worktree conflict resolution");
        prot.active_run_shorts.entry(run_short.clone()).or_insert_with(|| (rid.to_string(), reason.into()));
        prot.active.insert_path(worktrees_root.join(&run_short).join(&task_short), rid, Some(tid), reason).await;
        prot.active.insert_branch(&format!("lokiro/{run_short}/{task_short}"), rid, Some(tid), reason);
    }

    for rec in state.store.list_pending_worktree_merges_for_workspace(workspace_id).await? {
        if active_run_ids.contains(&rec.run_id) {
            prot.active.protect_entry(&rec.worktree_path, &rec.branch, &rec.run_id, Some(&rec.task_id), "pending worktree merge for active run").await;
        } else {
            prot.checkpoint.protect_entry(&rec.worktree_path, &rec.branch, &rec.run_id, Some(&rec.task_id), "pending worktree checkpoint/merge").await;
            prot.checkpoint_records.push(rec);
        }
    }

    if let Ok(conflicts) = state.store.list_worktree_merge_conflicts(workspace_id, None).await {
        for c in conflicts {
            match c.status {
                WorktreeConflictStatus::Resolving => prot.active.protect_entry(&c.worktree_path, &c.branch, &c.run_id, Some(&c.incoming_task_id), "active merge conflict resolution").await,
                WorktreeConflictStatus::Escalated if !active_run_ids.contains(&c.run_id) => {
                    prot.checkpoint.protect_entry(&c.worktree_path, &c.branch, &c.run_id, Some(&c.incoming_task_id), "escalated worktree merge conflict awaiting human action").await;
                }
                _ => {}
            }
        }
    }
    Ok(prot)
}

async fn classify_entry(entry: ManagedWorktreeEntry, repo_root: &Path, prot: &WorkspaceWorktreeProtection) -> WorkspaceWorktreeInfo {
    let path_keys = if let Some(ref wt_path) = entry.worktree_path {
        gc_candidate_path_keys(wt_path).await
    } else if let (Some(rs), Some(ts)) = (&entry.run_short, &entry.task_short) {
        gc_candidate_path_keys(&repo_root.join(".lokiro").join("worktrees").join(rs).join(ts)).await
    } else { Vec::new() };

    if let Some((run_id, task_id, reason)) = prot.active.match_meta(entry.branch.as_deref(), &path_keys) {
        return WorkspaceWorktreeInfo { entry, status: WorktreeProtectionStatus::ActiveRun, run_id: Some(run_id), task_id, reason: Some(reason) };
    }
    if let Some(ref rs) = entry.run_short && let Some((run_id, reason)) = prot.active_run_shorts.get(rs) {
        return WorkspaceWorktreeInfo { entry, status: WorktreeProtectionStatus::ActiveRun, run_id: Some(run_id.clone()), task_id: None, reason: Some(reason.clone()) };
    }
    if path_matches_any_key(&path_keys, &prot.active.path_keys) {
        return WorkspaceWorktreeInfo { entry, status: WorktreeProtectionStatus::ActiveRun, run_id: None, task_id: None, reason: Some("protected by active workflow run".into()) };
    }
    if let Some((run_id, task_id, reason)) = prot.checkpoint.match_meta(entry.branch.as_deref(), &path_keys) {
        return WorkspaceWorktreeInfo { entry, status: WorktreeProtectionStatus::PendingCheckpoint, run_id: Some(run_id), task_id, reason: Some(reason) };
    }
    if path_matches_any_key(&path_keys, &prot.checkpoint.path_keys) {
        return WorkspaceWorktreeInfo { entry, status: WorktreeProtectionStatus::PendingCheckpoint, run_id: None, task_id: None, reason: Some("protected by pending worktree checkpoint/merge".into()) };
    }

    let (run_id, reason) = match entry.run_short.as_deref().and_then(|rs| prot.all_runs_by_short.get(rs)) {
        Some(run) => (Some(run.id.clone()), Some(format!("orphaned worktree/branch from {} run", run.status.as_str()))),
        None => (None, Some("orphaned worktree/branch with no active run".into())),
    };
    WorkspaceWorktreeInfo { entry, status: WorktreeProtectionStatus::Stale, run_id, task_id: None, reason }
}

async fn emit_worktree_pruned_audit(state: &AppState, workspace_id: &str, run_id: Option<&str>, include_checkpoints: bool, report: &PruneWorktreesReport) {
    let mut payload = json!({
        "dry_run": report.dry_run, "include_checkpoints": include_checkpoints,
        "removed_worktrees": report.removed_worktrees.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
        "removed_branches": report.removed_branches,
        "removed_empty_run_dirs": report.removed_empty_run_dirs.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
        "skipped_protected_count": report.skipped_protected.len(), "git_pruned": report.git_pruned, "errors": report.errors,
    });
    if let Some(rid) = run_id && let Some(obj) = payload.as_object_mut() {
        obj.insert("scope".into(), json!("terminal_run"));
        obj.insert("run_id".into(), json!(rid));
    }
    let _ = state.store.append_audit_event(workspace_id, run_id, None, None, "worktree.pruned", "system:worktree_gc", payload).await;
}

/// Inspects all Lokiro-managed worktrees, orphaned `lokiro/*` branches, and stale empty run directories in `workspace_id`.
pub async fn inspect_workspace_worktrees(state: &AppState, workspace_id: &str) -> LokiroResult<WorkspaceWorktreesInventory> {
    let ws = state.store.get_workspace(workspace_id).await?;
    let repo_root = resolve_workspace_repo_root(&ws.root_path);
    let protection = collect_workspace_protection(state, workspace_id, &repo_root).await?;
    let raw_entries = if repo_root.exists() { state.worktree_mgr.list_lokiro_worktrees(&repo_root).await? } else { Vec::new() };

    let (mut worktrees, mut active_run_count, mut pending_checkpoint_count, mut stale_count) = (Vec::with_capacity(raw_entries.len()), 0, 0, 0);
    for entry in raw_entries {
        let info = classify_entry(entry, &repo_root, &protection).await;
        match info.status {
            WorktreeProtectionStatus::ActiveRun => active_run_count += 1,
            WorktreeProtectionStatus::PendingCheckpoint => pending_checkpoint_count += 1,
            WorktreeProtectionStatus::Stale => stale_count += 1,
        }
        worktrees.push(info);
    }

    let raw_empty_dirs = if repo_root.exists() { state.worktree_mgr.list_empty_run_dirs(&repo_root).await? } else { Vec::new() };
    let mut empty_run_dirs = Vec::new();
    for dir in raw_empty_dirs {
        if !path_matches_any_key(&gc_candidate_path_keys(&dir).await, &protection.active.path_keys) { empty_run_dirs.push(dir); }
    }
    Ok(WorkspaceWorktreesInventory { workspace_id: workspace_id.to_string(), repo_root, worktrees, empty_run_dirs, active_run_count, pending_checkpoint_count, stale_count })
}

/// Prunes stale worktrees, orphaned `lokiro/*` branches, and empty `<run_short>` directories for `workspace_id`.
pub async fn prune_workspace_stale_worktrees(state: &AppState, workspace_id: &str, dry_run: bool, include_checkpoints: bool) -> LokiroResult<PruneWorktreesReport> {
    let ws = state.store.get_workspace(workspace_id).await?;
    let repo_root = resolve_workspace_repo_root(&ws.root_path);
    if !repo_root.exists() { return Ok(PruneWorktreesReport { dry_run, ..PruneWorktreesReport::default() }); }

    let lock = state.repo_lock(repo_root.clone()).await;
    let _guard = lock.lock().await;
    let protection = collect_workspace_protection(state, workspace_id, &repo_root).await?;

    let mut protected_branches = protection.active.branches.clone();
    let mut protected_paths = protection.active.paths.clone();
    if !include_checkpoints {
        protected_branches.extend(protection.checkpoint.branches.iter().cloned());
        protected_paths.extend(protection.checkpoint.paths.iter().cloned());
    }
    let report = state.worktree_mgr.prune_stale_worktrees(&repo_root, &protected_branches, &protected_paths, dry_run).await?;

    if !dry_run && include_checkpoints {
        let removed_branches: HashSet<&str> = report.removed_branches.iter().map(String::as_str).collect();
        let mut removed_path_keys = HashSet::new();
        for p in &report.removed_worktrees { removed_path_keys.extend(gc_candidate_path_keys(p).await); }
        for rec in &protection.checkpoint_records {
            let wt_path = Path::new(&rec.worktree_path);
            let path_keys = gc_candidate_path_keys(wt_path).await;
            if removed_branches.contains(rec.branch.as_str()) || path_keys.iter().any(|k| removed_path_keys.contains(k)) || !wt_path.exists() {
                let _ = state.store.take_pending_worktree_merge(&rec.run_id, &rec.task_id).await;
            }
        }
    }
    if !dry_run && report.has_removals() { emit_worktree_pruned_audit(state, workspace_id, None, include_checkpoints, &report).await; }
    Ok(report)
}

/// Safely cleans up empty `<run_short>` directories and unprotected residual worktrees/branches belonging to a terminated `run_id`.
pub(super) async fn cleanup_terminal_run_worktrees(state: &AppState, workspace_id: &str, run_id: &str) {
    let Ok(run) = state.store.get_run(run_id).await else { return; };
    if is_non_terminal_run_status(run.status) { return; }
    let Ok(ws) = state.store.get_workspace(workspace_id).await else { return; };
    let repo_root = resolve_workspace_repo_root(&ws.root_path);
    if !repo_root.exists() { return; }

    let lock = state.repo_lock(repo_root.clone()).await;
    let _guard = lock.lock().await;
    let Ok(protection) = collect_workspace_protection(state, workspace_id, &repo_root).await else { return; };
    let target_run_short = short_id(run_id);
    if protection.active_run_shorts.contains_key(&target_run_short) { return; }

    let (mut protected_branches, mut protected_paths) = (protection.active.branches, protection.active.paths);
    protected_branches.extend(protection.checkpoint.branches);
    protected_paths.extend(protection.checkpoint.paths);

    if let Ok(entries) = state.worktree_mgr.list_lokiro_worktrees(&repo_root).await {
        for entry in entries {
            if entry.run_short.as_deref() != Some(target_run_short.as_str()) {
                if let Some(p) = entry.worktree_path { protected_paths.insert(p); }
                if let Some(b) = entry.branch { protected_branches.insert(b); }
            }
        }
    }
    let worktrees_root = repo_root.join(".lokiro").join("worktrees");
    if worktrees_root.is_dir() && let Ok(mut run_dirs) = tokio::fs::read_dir(&worktrees_root).await {
        while let Ok(Some(ent)) = run_dirs.next_entry().await {
            if let Ok(ft) = ent.file_type().await && ft.is_dir() && ent.file_name().to_string_lossy() != target_run_short {
                protected_paths.insert(ent.path());
            }
        }
    }
    match state.worktree_mgr.prune_stale_worktrees(&repo_root, &protected_branches, &protected_paths, false).await {
        Ok(report) if report.has_removals() => emit_worktree_pruned_audit(state, workspace_id, Some(run_id), false, &report).await,
        Ok(_) => {}
        Err(err) => tracing::debug!(%workspace_id, %run_id, error = %err, "terminal run worktree cleanup failed"),
    }
}

/// Periodic reaper sweep that prunes unprotected stale worktrees and empty run directories across all workspaces.
pub async fn reap_stale_worktrees_all_workspaces(state: &AppState) {
    let Ok(workspaces) = state.store.list_workspaces().await else { return; };
    let mut seen_roots = HashSet::new();
    for ws in workspaces {
        let key = gc_path_key(&resolve_workspace_repo_root(&ws.root_path));
        if key.is_empty() || !seen_roots.insert(key) { continue; }
        match prune_workspace_stale_worktrees(state, &ws.id, false, false).await {
            Ok(report) if report.has_removals() => tracing::info!(workspace_id = %ws.id, removed_worktrees = report.removed_worktrees.len(), removed_branches = report.removed_branches.len(), removed_empty_run_dirs = report.removed_empty_run_dirs.len(), "reaped stale workspace worktrees"),
            Ok(_) => {}
            Err(err) => tracing::debug!(workspace_id = %ws.id, error = %err, "periodic worktree GC failed"),
        }
    }
}

/// Gracefully shuts down the background orchestrator loop, aborts any in-flight workers,
/// releases in-memory file leases, compacts caches, and flushes/truncates the SQLite WAL journal.
pub async fn shutdown_orchestrator_and_store(state: &AppState, orchestrator: JoinHandle<()>) {
    orchestrator.abort();
    let _ = tokio::time::timeout(Duration::from_secs(3), orchestrator).await;
    let active_handles: Vec<(String, JoinHandle<()>)> = state.active_runs.write().await.drain().collect();
    for (run_id, handle) in active_handles {
        handle.abort();
        let _ = tokio::time::timeout(Duration::from_millis(500), handle).await;
        let _ = state.abort_in_flight_run_steps(&run_id).await;
    }
    let remaining_run_ids: HashSet<String> = state.in_flight_steps.lock().await.iter().map(|(rid, _)| rid.clone()).collect();
    for run_id in remaining_run_ids { let _ = state.abort_in_flight_run_steps(&run_id).await; }
    state.pending_runtime_approvals.lock().await.clear();
    let _ = state.lease_mgr.sweep_expired(chrono::DateTime::<Utc>::MAX_UTC);
    state.prune_idle_caches().await;
    state.store.shutdown_checkpoint().await;
}
