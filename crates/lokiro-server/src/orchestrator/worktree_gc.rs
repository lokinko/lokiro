use super::*;

use lokiro_core::{RunStatus, WorkflowRun};
use lokiro_runtime::{ManagedWorktreeEntry, PruneWorktreesReport};

/// Protection classification for a Lokiro-managed worktree or branch in a workspace.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeProtectionStatus {
    ActiveRun,
    PendingCheckpoint,
    Stale,
}

/// Enriched view of a Lokiro-managed worktree/branch annotated with workspace protection state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceWorktreeInfo {
    #[serde(flatten)]
    pub entry: ManagedWorktreeEntry,
    pub status: WorktreeProtectionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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
struct WorkspaceWorktreeProtection {
    all_runs_by_short: HashMap<String, WorkflowRun>,
    active_run_shorts: HashMap<String, (String, String)>,
    active_protected_paths: HashSet<PathBuf>,
    active_path_keys: HashSet<String>,
    active_protected_branches: HashSet<String>,
    active_meta_by_path: HashMap<String, (String, Option<String>, String)>,
    active_meta_by_branch: HashMap<String, (String, Option<String>, String)>,
    checkpoint_records: Vec<PendingWorktreeMergeRecord>,
    checkpoint_protected_paths: HashSet<PathBuf>,
    checkpoint_path_keys: HashSet<String>,
    checkpoint_protected_branches: HashSet<String>,
    checkpoint_meta_by_path: HashMap<String, (String, String, String)>,
    checkpoint_meta_by_branch: HashMap<String, (String, String, String)>,
}

fn is_non_terminal_run_status(status: RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Pending | RunStatus::Running | RunStatus::WaitingApproval | RunStatus::Paused
    )
}

fn resolve_workspace_repo_root(raw_root: &str) -> PathBuf {
    let resolved = crate::workspace_path::resolve_local_workspace_root_path(raw_root);
    if resolved.is_empty() { PathBuf::from(raw_root) } else { PathBuf::from(resolved) }
}

fn normalize_branch_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("refs/heads/").unwrap_or(trimmed);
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
    {
        s = s.to_lowercase();
    }
    s
}

async fn gc_candidate_path_keys(path: &Path) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    let lexical = gc_path_key(path);
    if !lexical.is_empty() { out.push(lexical); }
    if let Ok(canon) = tokio::fs::canonicalize(path).await {
        let canon_key = gc_path_key(&canon);
        if !canon_key.is_empty() && !out.contains(&canon_key) {
            out.push(canon_key);
        }
    }
    out
}

fn path_matches_any_key(keys: &[String], protected_keys: &HashSet<String>) -> bool {
    for k in keys {
        if protected_keys.contains(k) { return true; }
        for pk in protected_keys {
            if k.starts_with(pk.as_str()) && k.as_bytes().get(pk.len()) == Some(&b'/') {
                return true;
            }
        }
    }
    false
}

async fn insert_active_path(
    protection: &mut WorkspaceWorktreeProtection,
    path: PathBuf,
    run_id: &str,
    task_id: Option<&str>,
    reason: &str,
) {
    let keys = gc_candidate_path_keys(&path).await;
    for k in keys {
        protection.active_path_keys.insert(k.clone());
        protection
            .active_meta_by_path
            .entry(k)
            .or_insert_with(|| (run_id.to_string(), task_id.map(ToString::to_string), reason.to_string()));
    }
    protection.active_protected_paths.insert(path);
}

fn insert_active_branch(
    protection: &mut WorkspaceWorktreeProtection,
    branch: &str,
    run_id: &str,
    task_id: Option<&str>,
    reason: &str,
) {
    if let Some(norm) = normalize_branch_name(branch) {
        protection.active_protected_branches.insert(norm.clone());
        protection
            .active_meta_by_branch
            .entry(norm)
            .or_insert_with(|| (run_id.to_string(), task_id.map(ToString::to_string), reason.to_string()));
    }
}

async fn insert_checkpoint_path(
    protection: &mut WorkspaceWorktreeProtection,
    path: PathBuf,
    run_id: &str,
    task_id: &str,
    reason: &str,
) {
    let keys = gc_candidate_path_keys(&path).await;
    for k in keys {
        protection.checkpoint_path_keys.insert(k.clone());
        protection
            .checkpoint_meta_by_path
            .entry(k)
            .or_insert_with(|| (run_id.to_string(), task_id.to_string(), reason.to_string()));
    }
    protection.checkpoint_protected_paths.insert(path);
}

fn insert_checkpoint_branch(
    protection: &mut WorkspaceWorktreeProtection,
    branch: &str,
    run_id: &str,
    task_id: &str,
    reason: &str,
) {
    if let Some(norm) = normalize_branch_name(branch) {
        protection.checkpoint_protected_branches.insert(norm.clone());
        protection
            .checkpoint_meta_by_branch
            .entry(norm)
            .or_insert_with(|| (run_id.to_string(), task_id.to_string(), reason.to_string()));
    }
}

async fn collect_workspace_protection(
    state: &AppState,
    workspace_id: &str,
    repo_root: &Path,
) -> LokiroResult<WorkspaceWorktreeProtection> {
    let mut protection = WorkspaceWorktreeProtection::default();
    let worktrees_root = repo_root.join(".lokiro").join("worktrees");

    let runs = state.store.list_runs(workspace_id).await?;
    let mut ws_run_ids: HashSet<String> = HashSet::with_capacity(runs.len());
    let mut active_run_ids: HashSet<String> = HashSet::new();

    for run in runs {
        ws_run_ids.insert(run.id.clone());
        let run_short = short_id(&run.id);
        protection.all_runs_by_short.entry(run_short.clone()).or_insert_with(|| run.clone());

        if is_non_terminal_run_status(run.status) {
            active_run_ids.insert(run.id.clone());
            let reason = format!("active workflow run ({})", run.status.as_str());
            protection
                .active_run_shorts
                .entry(run_short.clone())
                .or_insert_with(|| (run.id.clone(), reason.clone()));
            let run_dir = worktrees_root.join(&run_short);
            insert_active_path(&mut protection, run_dir, &run.id, None, &reason).await;

            if let Ok(steps) = state.store.list_run_steps(&run.id).await {
                for step in steps {
                    let task_short = short_id(&step.task_id);
                    let branch = format!("lokiro/{run_short}/{task_short}");
                    insert_active_branch(&mut protection, &branch, &run.id, Some(&step.task_id), &reason);
                    if let Some(wt_path) = step.worktree_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        insert_active_path(&mut protection, PathBuf::from(wt_path), &run.id, Some(&step.task_id), &reason).await;
                    }
                }
            }
        }
    }

    // Protect any process-local active run JoinHandles that haven't finished yet.
    let live_run_ids: Vec<String> = {
        let guard = state.active_runs.read().await;
        guard
            .iter()
            .filter(|(rid, handle)| !handle.is_finished() && ws_run_ids.contains(*rid))
            .map(|(rid, _)| rid.clone())
            .collect()
    };
    for rid in live_run_ids {
        active_run_ids.insert(rid.clone());
        let run_short = short_id(&rid);
        let reason = "active orchestrator run worker";
        protection
            .active_run_shorts
            .entry(run_short.clone())
            .or_insert_with(|| (rid.clone(), reason.to_string()));
        insert_active_path(&mut protection, worktrees_root.join(&run_short), &rid, None, reason).await;
    }

    // Protect all in-flight step workers belonging to this workspace.
    let in_flight_snapshot: Vec<(String, String)> = {
        let guard = state.in_flight_steps.lock().await;
        guard.iter().cloned().collect()
    };
    for (rid, tid) in in_flight_snapshot {
        let in_workspace = ws_run_ids.contains(&rid)
            || state
                .store
                .get_run(&rid)
                .await
                .is_ok_and(|r| r.workspace_id == workspace_id);
        if !in_workspace { continue; }
        active_run_ids.insert(rid.clone());
        let run_short = short_id(&rid);
        let task_short = short_id(&tid);
        let reason = "in-flight step worker";
        protection
            .active_run_shorts
            .entry(run_short.clone())
            .or_insert_with(|| (rid.clone(), reason.to_string()));
        insert_active_path(&mut protection, worktrees_root.join(&run_short), &rid, None, reason).await;
        insert_active_path(
            &mut protection,
            worktrees_root.join(&run_short).join(&task_short),
            &rid,
            Some(&tid),
            reason,
        )
        .await;
        insert_active_branch(&mut protection, &format!("lokiro/{run_short}/{task_short}"), &rid, Some(&tid), reason);
    }

    // Protect any in-flight conflict resolutions for this workspace.
    let in_flight_conflicts_snapshot: Vec<String> = {
        let guard = state.in_flight_conflicts.lock().await;
        guard.iter().cloned().collect()
    };
    for key in in_flight_conflicts_snapshot {
        let Some((rid, tid)) = key.split_once(':') else { continue; };
        if !ws_run_ids.contains(rid) { continue; }
        active_run_ids.insert(rid.to_string());
        let run_short = short_id(rid);
        let task_short = short_id(tid);
        let reason = "in-flight worktree conflict resolution";
        protection
            .active_run_shorts
            .entry(run_short.clone())
            .or_insert_with(|| (rid.to_string(), reason.to_string()));
        insert_active_path(
            &mut protection,
            worktrees_root.join(&run_short).join(&task_short),
            rid,
            Some(tid),
            reason,
        )
        .await;
        insert_active_branch(&mut protection, &format!("lokiro/{run_short}/{task_short}"), rid, Some(tid), reason);
    }

    // Protect persisted `pending_worktree_merges` (active run items get `ActiveRun`, terminal run checkpoints get `PendingCheckpoint`).
    let pending_merges = state.store.list_pending_worktree_merges_for_workspace(workspace_id).await?;
    for rec in pending_merges {
        if active_run_ids.contains(&rec.run_id) {
            let reason = "pending worktree merge for active run";
            if !rec.worktree_path.trim().is_empty() {
                insert_active_path(
                    &mut protection,
                    PathBuf::from(&rec.worktree_path),
                    &rec.run_id,
                    Some(&rec.task_id),
                    reason,
                )
                .await;
            }
            insert_active_branch(&mut protection, &rec.branch, &rec.run_id, Some(&rec.task_id), reason);
        } else {
            let reason = "pending worktree checkpoint/merge";
            if !rec.worktree_path.trim().is_empty() {
                insert_checkpoint_path(
                    &mut protection,
                    PathBuf::from(&rec.worktree_path),
                    &rec.run_id,
                    &rec.task_id,
                    reason,
                )
                .await;
            }
            insert_checkpoint_branch(&mut protection, &rec.branch, &rec.run_id, &rec.task_id, reason);
            protection.checkpoint_records.push(rec);
        }
    }

    // Also protect unresolved `worktree_merge_conflicts` (`Resolving` -> ActiveRun, `Escalated` -> PendingCheckpoint).
    if let Ok(conflicts) = state.store.list_worktree_merge_conflicts(workspace_id, None).await {
        for conflict in conflicts {
            match conflict.status {
                WorktreeConflictStatus::Resolving => {
                    let reason = "active merge conflict resolution";
                    if !conflict.worktree_path.trim().is_empty() {
                        insert_active_path(
                            &mut protection,
                            PathBuf::from(&conflict.worktree_path),
                            &conflict.run_id,
                            Some(&conflict.incoming_task_id),
                            reason,
                        )
                        .await;
                    }
                    insert_active_branch(
                        &mut protection,
                        &conflict.branch,
                        &conflict.run_id,
                        Some(&conflict.incoming_task_id),
                        reason,
                    );
                }
                WorktreeConflictStatus::Escalated => {
                    if !active_run_ids.contains(&conflict.run_id) {
                        let reason = "escalated worktree merge conflict awaiting human action";
                        if !conflict.worktree_path.trim().is_empty() {
                            insert_checkpoint_path(
                                &mut protection,
                                PathBuf::from(&conflict.worktree_path),
                                &conflict.run_id,
                                &conflict.incoming_task_id,
                                reason,
                            )
                            .await;
                        }
                        insert_checkpoint_branch(
                            &mut protection,
                            &conflict.branch,
                            &conflict.run_id,
                            &conflict.incoming_task_id,
                            reason,
                        );
                    }
                }
                WorktreeConflictStatus::Resolved | WorktreeConflictStatus::Failed => {}
            }
        }
    }

    Ok(protection)
}

async fn classify_entry(
    entry: ManagedWorktreeEntry,
    repo_root: &Path,
    protection: &WorkspaceWorktreeProtection,
) -> WorkspaceWorktreeInfo {
    let worktrees_root = repo_root.join(".lokiro").join("worktrees");
    let path_keys = if let Some(ref wt_path) = entry.worktree_path {
        gc_candidate_path_keys(wt_path).await
    } else if let (Some(rs), Some(ts)) = (&entry.run_short, &entry.task_short) {
        gc_candidate_path_keys(&worktrees_root.join(rs).join(ts)).await
    } else {
        Vec::new()
    };

    // 1. Active run / in-flight step protection (highest priority).
    if let Some(ref branch) = entry.branch
        && let Some((run_id, task_id, reason)) = protection.active_meta_by_branch.get(branch)
    {
        return WorkspaceWorktreeInfo {
            entry,
            status: WorktreeProtectionStatus::ActiveRun,
            run_id: Some(run_id.clone()),
            task_id: task_id.clone(),
            reason: Some(reason.clone()),
        };
    }
    if let Some((run_id, task_id, reason)) = path_keys.iter().find_map(|k| protection.active_meta_by_path.get(k)) {
        return WorkspaceWorktreeInfo {
            entry,
            status: WorktreeProtectionStatus::ActiveRun,
            run_id: Some(run_id.clone()),
            task_id: task_id.clone(),
            reason: Some(reason.clone()),
        };
    }
    if let Some(ref rs) = entry.run_short
        && let Some((run_id, reason)) = protection.active_run_shorts.get(rs)
    {
        return WorkspaceWorktreeInfo {
            entry,
            status: WorktreeProtectionStatus::ActiveRun,
            run_id: Some(run_id.clone()),
            task_id: None,
            reason: Some(reason.clone()),
        };
    }
    if path_matches_any_key(&path_keys, &protection.active_path_keys) {
        return WorkspaceWorktreeInfo {
            entry,
            status: WorktreeProtectionStatus::ActiveRun,
            run_id: None,
            task_id: None,
            reason: Some("protected by active workflow run".to_string()),
        };
    }

    // 2. Pending checkpoint / merge protection.
    if let Some(ref branch) = entry.branch
        && let Some((run_id, task_id, reason)) = protection.checkpoint_meta_by_branch.get(branch)
    {
        return WorkspaceWorktreeInfo {
            entry,
            status: WorktreeProtectionStatus::PendingCheckpoint,
            run_id: Some(run_id.clone()),
            task_id: Some(task_id.clone()),
            reason: Some(reason.clone()),
        };
    }
    if let Some((run_id, task_id, reason)) = path_keys.iter().find_map(|k| protection.checkpoint_meta_by_path.get(k)) {
        return WorkspaceWorktreeInfo {
            entry,
            status: WorktreeProtectionStatus::PendingCheckpoint,
            run_id: Some(run_id.clone()),
            task_id: Some(task_id.clone()),
            reason: Some(reason.clone()),
        };
    }
    if path_matches_any_key(&path_keys, &protection.checkpoint_path_keys) {
        return WorkspaceWorktreeInfo {
            entry,
            status: WorktreeProtectionStatus::PendingCheckpoint,
            run_id: None,
            task_id: None,
            reason: Some("protected by pending worktree checkpoint/merge".to_string()),
        };
    }

    // 3. Stale (safe to prune).
    let (run_id, reason) = match entry
        .run_short
        .as_deref()
        .and_then(|rs| protection.all_runs_by_short.get(rs))
    {
        Some(run) => (
            Some(run.id.clone()),
            Some(format!("orphaned worktree/branch from {} run", run.status.as_str())),
        ),
        None => (None, Some("orphaned worktree/branch with no active run".to_string())),
    };

    WorkspaceWorktreeInfo {
        entry,
        status: WorktreeProtectionStatus::Stale,
        run_id,
        task_id: None,
        reason,
    }
}

/// Inspects all Lokiro-managed worktrees, orphaned `lokiro/*` branches, and stale empty run
/// directories in `workspace_id`, annotating each entry as `active_run`, `pending_checkpoint`, or `stale`.
pub async fn inspect_workspace_worktrees(
    state: &AppState,
    workspace_id: &str,
) -> LokiroResult<WorkspaceWorktreesInventory> {
    let ws = state.store.get_workspace(workspace_id).await?;
    let repo_root = resolve_workspace_repo_root(&ws.root_path);
    let protection = collect_workspace_protection(state, workspace_id, &repo_root).await?;

    let raw_entries = if repo_root.exists() {
        state.worktree_mgr.list_lokiro_worktrees(&repo_root).await?
    } else {
        Vec::new()
    };

    let mut worktrees = Vec::with_capacity(raw_entries.len());
    let mut active_run_count = 0usize;
    let mut pending_checkpoint_count = 0usize;
    let mut stale_count = 0usize;

    for entry in raw_entries {
        let info = classify_entry(entry, &repo_root, &protection).await;
        match info.status {
            WorktreeProtectionStatus::ActiveRun => active_run_count += 1,
            WorktreeProtectionStatus::PendingCheckpoint => pending_checkpoint_count += 1,
            WorktreeProtectionStatus::Stale => stale_count += 1,
        }
        worktrees.push(info);
    }

    let raw_empty_dirs = if repo_root.exists() {
        state.worktree_mgr.list_empty_run_dirs(&repo_root).await?
    } else {
        Vec::new()
    };
    let mut empty_run_dirs = Vec::new();
    for dir in raw_empty_dirs {
        let keys = gc_candidate_path_keys(&dir).await;
        if !path_matches_any_key(&keys, &protection.active_path_keys) {
            empty_run_dirs.push(dir);
        }
    }

    Ok(WorkspaceWorktreesInventory {
        workspace_id: workspace_id.to_string(),
        repo_root,
        worktrees,
        empty_run_dirs,
        active_run_count,
        pending_checkpoint_count,
        stale_count,
    })
}

/// Prunes stale worktrees, orphaned `lokiro/*` branches, and empty `<run_short>` directories for
/// `workspace_id`.
///
/// Always protects non-terminal runs (`Pending`/`Running`/`WaitingApproval`/`Paused`) and
/// `in_flight_steps`. Preserves `pending_worktree_merges` checkpoints unless `include_checkpoints`
/// is `true`. Appends a `worktree.pruned` audit event whenever actual removals occur.
pub async fn prune_workspace_stale_worktrees(
    state: &AppState,
    workspace_id: &str,
    dry_run: bool,
    include_checkpoints: bool,
) -> LokiroResult<PruneWorktreesReport> {
    let ws = state.store.get_workspace(workspace_id).await?;
    let repo_root = resolve_workspace_repo_root(&ws.root_path);
    if !repo_root.exists() {
        return Ok(PruneWorktreesReport { dry_run, ..PruneWorktreesReport::default() });
    }

    let lock = state.repo_lock(repo_root.clone()).await;
    let _guard = lock.lock().await;

    let protection = collect_workspace_protection(state, workspace_id, &repo_root).await?;

    let mut protected_branches = protection.active_protected_branches.clone();
    let mut protected_paths = protection.active_protected_paths.clone();
    if !include_checkpoints {
        protected_branches.extend(protection.checkpoint_protected_branches.iter().cloned());
        protected_paths.extend(protection.checkpoint_protected_paths.iter().cloned());
    }

    let report = state
        .worktree_mgr
        .prune_stale_worktrees(&repo_root, &protected_branches, &protected_paths, dry_run)
        .await?;

    if !dry_run && include_checkpoints {
        let removed_branches_set: HashSet<&str> = report.removed_branches.iter().map(String::as_str).collect();
        let mut removed_path_keys: HashSet<String> = HashSet::new();
        for p in &report.removed_worktrees {
            for k in gc_candidate_path_keys(p).await {
                removed_path_keys.insert(k);
            }
        }
        for rec in &protection.checkpoint_records {
            let wt_path = Path::new(&rec.worktree_path);
            let path_keys = gc_candidate_path_keys(wt_path).await;
            let was_removed = removed_branches_set.contains(rec.branch.as_str())
                || path_keys.iter().any(|k| removed_path_keys.contains(k))
                || !wt_path.exists();
            if was_removed {
                let _ = state.store.take_pending_worktree_merge(&rec.run_id, &rec.task_id).await;
            }
        }
    }

    if !dry_run && report.has_removals() {
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                None,
                None,
                None,
                "worktree.pruned",
                "system:worktree_gc",
                json!({
                    "dry_run": report.dry_run,
                    "include_checkpoints": include_checkpoints,
                    "removed_worktrees": report.removed_worktrees.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
                    "removed_branches": report.removed_branches,
                    "removed_empty_run_dirs": report.removed_empty_run_dirs.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
                    "skipped_protected_count": report.skipped_protected.len(),
                    "git_pruned": report.git_pruned,
                    "errors": report.errors,
                }),
            )
            .await;
    }

    Ok(report)
}

/// Safely cleans up empty `<run_short>` directories and unprotected residual worktrees/branches
/// belonging specifically to a terminated `run_id`, without disturbing other runs or checkpoints.
pub(super) async fn cleanup_terminal_run_worktrees(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
) {
    let Ok(run) = state.store.get_run(run_id).await else { return; };
    if is_non_terminal_run_status(run.status) { return; }

    let Ok(ws) = state.store.get_workspace(workspace_id).await else { return; };
    let repo_root = resolve_workspace_repo_root(&ws.root_path);
    if !repo_root.exists() { return; }

    let lock = state.repo_lock(repo_root.clone()).await;
    let _guard = lock.lock().await;

    let Ok(protection) = collect_workspace_protection(state, workspace_id, &repo_root).await else { return; };
    let target_run_short = short_id(run_id);
    if protection.active_run_shorts.contains_key(&target_run_short) {
        return;
    }

    let mut protected_branches = protection.active_protected_branches;
    protected_branches.extend(protection.checkpoint_protected_branches);
    let mut protected_paths = protection.active_protected_paths;
    protected_paths.extend(protection.checkpoint_protected_paths);

    // Scope cleanup strictly to `target_run_short` by protecting all entries and run dirs of other runs.
    let worktrees_root = repo_root.join(".lokiro").join("worktrees");
    if let Ok(entries) = state.worktree_mgr.list_lokiro_worktrees(&repo_root).await {
        for entry in entries {
            if entry.run_short.as_deref() != Some(target_run_short.as_str()) {
                if let Some(p) = entry.worktree_path { protected_paths.insert(p); }
                if let Some(b) = entry.branch { protected_branches.insert(b); }
            }
        }
    }
    if worktrees_root.is_dir()
        && let Ok(mut run_dirs) = tokio::fs::read_dir(&worktrees_root).await
    {
        while let Ok(Some(ent)) = run_dirs.next_entry().await {
            if let Ok(ft) = ent.file_type().await && ft.is_dir() {
                let name = ent.file_name().to_string_lossy().into_owned();
                if name != target_run_short {
                    protected_paths.insert(ent.path());
                }
            }
        }
    }

    match state
        .worktree_mgr
        .prune_stale_worktrees(&repo_root, &protected_branches, &protected_paths, false)
        .await
    {
        Ok(report) if report.has_removals() => {
            let _ = state
                .store
                .append_audit_event(
                    workspace_id,
                    Some(run_id),
                    None,
                    None,
                    "worktree.pruned",
                    "system:worktree_gc",
                    json!({
                        "scope": "terminal_run",
                        "run_id": run_id,
                        "dry_run": false,
                        "include_checkpoints": false,
                        "removed_worktrees": report.removed_worktrees.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
                        "removed_branches": report.removed_branches,
                        "removed_empty_run_dirs": report.removed_empty_run_dirs.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
                        "skipped_protected_count": report.skipped_protected.len(),
                        "git_pruned": report.git_pruned,
                        "errors": report.errors,
                    }),
                )
                .await;
        }
        Ok(_) => {}
        Err(err) => {
            tracing::debug!(%workspace_id, %run_id, error = %err, "terminal run worktree cleanup failed");
        }
    }
}

/// Periodic reaper sweep that prunes unprotected stale worktrees and empty run directories across
/// all registered workspaces while preserving active runs, in-flight steps, and checkpoints.
pub async fn reap_stale_worktrees_all_workspaces(state: &AppState) {
    let Ok(workspaces) = state.store.list_workspaces().await else { return; };
    let mut seen_roots: HashSet<String> = HashSet::new();

    for ws in workspaces {
        let repo_root = resolve_workspace_repo_root(&ws.root_path);
        let key = gc_path_key(&repo_root);
        if key.is_empty() || !seen_roots.insert(key) { continue; }

        match prune_workspace_stale_worktrees(state, &ws.id, false, false).await {
            Ok(report) if report.has_removals() => {
                tracing::info!(
                    workspace_id = %ws.id,
                    removed_worktrees = report.removed_worktrees.len(),
                    removed_branches = report.removed_branches.len(),
                    removed_empty_run_dirs = report.removed_empty_run_dirs.len(),
                    "reaped stale workspace worktrees"
                );
            }
            Ok(_) => {}
            Err(err) => {
                tracing::debug!(workspace_id = %ws.id, error = %err, "periodic worktree GC failed");
            }
        }
    }
}

/// Gracefully shuts down the background orchestrator loop, aborts any in-flight run/step workers,
/// releases in-memory file leases, compacts caches, and flushes/truncates the SQLite WAL journal.
pub async fn shutdown_orchestrator_and_store(state: &AppState, orchestrator: JoinHandle<()>) {
    orchestrator.abort();
    let _ = tokio::time::timeout(Duration::from_secs(3), orchestrator).await;

    let active_handles: Vec<(String, JoinHandle<()>)> = {
        let mut guard = state.active_runs.write().await;
        guard.drain().collect()
    };
    for (run_id, handle) in active_handles {
        handle.abort();
        let _ = tokio::time::timeout(Duration::from_millis(500), handle).await;
        let _ = state.abort_in_flight_run_steps(&run_id).await;
    }

    let remaining_run_ids: Vec<String> = {
        let in_flight = state.in_flight_steps.lock().await;
        in_flight
            .iter()
            .map(|(rid, _)| rid.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    };
    for run_id in remaining_run_ids {
        let _ = state.abort_in_flight_run_steps(&run_id).await;
    }

    state.pending_runtime_approvals.lock().await.clear();

    // Release all in-memory tracked file leases cleanly before exit.
    let _ = state.lease_mgr.sweep_expired(chrono::DateTime::<Utc>::MAX_UTC);
    state.prune_idle_caches().await;
    state.store.shutdown_checkpoint().await;
}
