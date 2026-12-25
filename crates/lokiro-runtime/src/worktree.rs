//! Isolated Git worktree provisioning, diff capture, merge, and cross-platform cleanup.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use lokiro_core::{LokiroError, LokiroResult};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};

use crate::non_empty_trimmed;

/// Default maximum patch size captured by [`WorktreeManager::capture_diff_summary`] (64 KiB).
pub const DEFAULT_MAX_PATCH_BYTES: usize = 64 * 1024;
const MAX_CONFLICT_EXCERPT_BYTES: usize = 8 * 1024;
const CONFLICT_CONTEXT_LINES: usize = 3;
const MAX_CONFLICT_EXCERPT_LINE_BYTES: usize = 1024;
const MAX_BOUNDED_STDERR_BYTES: usize = 8 * 1024;
const TRUNCATION_MARKER: &str = "\n... [truncated]";
const UNCACHED_GIT_PREFIX: [&str; 4] = ["-c", "core.fscache=false", "-c", "core.quotepath=false"];

/// Metadata describing an active isolated Git worktree for a workflow task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo { pub repo_root: PathBuf, pub worktree_path: PathBuf, pub branch: String, pub base_ref: String }

/// Summary of preserved worktree/branch progress used to inject concrete resume context into prompts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct WorktreeResumeState {
    pub branch: Option<String>, pub head_sha: Option<String>, pub target_branch: String, pub commits_ahead: u64,
    pub recent_commit_subjects: Vec<String>, pub changed_files: Vec<String>, pub diff_stat: String, pub has_uncommitted_changes: bool,
}

/// Captured diff summary and bounded patch text from a task worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSummary { pub changed_files: Vec<String>, pub stat: String, pub patch: String, pub truncated: bool }

/// Details for a single conflicted file encountered while merging a worktree branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConflictedFileInfo { pub path: String, pub target_commits: Vec<String>, pub conflict_excerpt: String }

/// Classifies whether a merge conflict is between committed branches or with uncommitted local changes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MergeConflictKind {
    #[default]
    BranchConflict,
    LocalWorkingTree,
}

/// Structured details captured when merging a worktree branch into `target_branch` hits conflicts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeConflictDetails {
    pub branch: String, pub target_branch: String, pub merge_base_sha: Option<String>,
    pub target_head_sha: Option<String>, pub branch_head_sha: Option<String>,
    pub conflicted_files: Vec<ConflictedFileInfo>, pub raw_output: String,
    #[serde(default)] pub conflict_kind: MergeConflictKind,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub local_diff_excerpt: Option<String>,
}

/// Prepared isolated detached merge worktree for reconciling branch changes with uncommitted local edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedLocalWipConflict {
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub target_branch: String,
    pub expected_target_head_sha: String,
    pub branch_head_sha: Option<String>,
    pub merge_commit_sha: String,
    pub merged_files: Vec<String>,
    pub colliding_paths: Vec<String>,
    pub conflicted_paths: Vec<String>,
    pub local_snapshots: HashMap<String, Option<String>>,
    pub local_diff_excerpt: String,
}

/// Outcome of preparing an isolated local-WIP conflict resolution worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalWipPrepOutcome {
    AlreadyMerged { merge_sha: String, branch_head_sha: Option<String> },
    BranchConflict(MergeConflictDetails),
    Prepared(PreparedLocalWipConflict),
}

/// Outcome of applying a resolved isolated local-WIP conflict back to `repo_root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalWipApplyOutcome {
    Merged { merge_sha: String, merged_files: Vec<String>, branch_head_sha: Option<String> },
    StaleTargetHead { expected: String, actual: Option<String> },
    LocalFilesChanged { changed_paths: Vec<String> },
}

/// Result of attempting to merge a task worktree branch into `target_branch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeWorktreeOutcome {
    Merged { merge_sha: String, merged_files: Vec<String>, branch_head_sha: Option<String> },
    Conflict(MergeConflictDetails),
}

/// Inventory entry describing a Lokiro-managed Git worktree directory and/or `lokiro/*` branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedWorktreeEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_short: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub task_short: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub worktree_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub head_sha: Option<String>,
    pub registered: bool, pub path_exists: bool, pub branch_exists: bool, pub prunable: bool, pub locked: bool,
}

/// Summary of a [`WorktreeManager::prune_stale_worktrees`] sweep (or dry-run preview).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct PruneWorktreesReport {
    pub dry_run: bool, pub removed_worktrees: Vec<PathBuf>, pub removed_branches: Vec<String>,
    pub removed_empty_run_dirs: Vec<PathBuf>, pub skipped_protected: Vec<ManagedWorktreeEntry>,
    pub git_pruned: bool, pub errors: Vec<String>,
}

impl PruneWorktreesReport {
    /// Returns `true` if at least one worktree, branch, or empty run directory was removed (or would be removed in `dry_run`).
    pub fn has_removals(&self) -> bool {
        !self.removed_worktrees.is_empty() || !self.removed_branches.is_empty() || !self.removed_empty_run_dirs.is_empty()
    }
}

/// Manages `.lokiro/worktrees/<run_short>/<task_short>` worktrees using `git`.
#[derive(Debug, Clone)]
pub struct WorktreeManager { max_patch_bytes: usize }

impl Default for WorktreeManager { fn default() -> Self { Self { max_patch_bytes: DEFAULT_MAX_PATCH_BYTES } } }

impl WorktreeManager {
    pub fn new() -> Self { Self::default() }
    pub fn with_max_patch_bytes(max_patch_bytes: usize) -> Self { Self { max_patch_bytes } }

    /// Creates an isolated Git worktree at `<repo_root>/.lokiro/worktrees/<run_short>/<task_short>`
    /// checked out on branch `lokiro/<run_short>/<task_short>`.
    pub async fn create_worktree(&self, repo_root: &Path, run_id: &str, task_id: &str, base_ref: Option<&str>) -> LokiroResult<WorktreeInfo> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let (worktree_path, branch) = worktree_slot(&clean_root, run_id, task_id);
        let resolved_base = resolve_base_ref(base_ref);

        if worktree_path.exists() {
            if is_git_worktree(&worktree_path) && current_branch(&worktree_path).await.as_deref() == Some(branch.as_str()) {
                return Ok(WorktreeInfo { repo_root: clean_root, worktree_path, branch, base_ref: resolved_base });
            }
            let wt_str = path_for_git(&worktree_path)?;
            if !run_git_ok(&clean_root, &["worktree", "remove", "--force", &wt_str]).await && worktree_path.exists() {
                let _ = tokio::fs::remove_dir_all(&worktree_path).await;
            }
            let _ = run_git_raw(&clean_root, &["worktree", "prune"]).await;
        }

        if let Some(parent) = worktree_path.parent() {
            tokio::fs::create_dir_all(parent).await
                .map_err(|e| LokiroError::Runtime(format!("failed to create worktree parent directory {}: {e}", parent.display())))?;
        }

        let wt_str = path_for_git(&worktree_path)?;
        let branch_exists = local_branch_exists(&clean_root, &branch).await;
        let add_args: Vec<&str> = if branch_exists { vec!["worktree", "add", &wt_str, &branch] } else { vec!["worktree", "add", "-b", &branch, &wt_str, &resolved_base] };
        if let Err(first_err) = run_git_checked(&clean_root, &add_args).await {
            let _ = run_git_raw(&clean_root, &["worktree", "prune"]).await;
            if run_git_checked(&clean_root, &add_args).await.is_err() {
                if branch_exists || run_git_ok(&clean_root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")]).await {
                    run_git_checked(&clean_root, &["worktree", "add", "-B", &branch, &wt_str, &resolved_base]).await?;
                } else { return Err(first_err); }
            }
        }
        Ok(WorktreeInfo { repo_root: clean_root, worktree_path, branch, base_ref: resolved_base })
    }

    /// Safely stages and commits partial uncommitted/untracked changes in `worktree_path` as a checkpoint commit.
    pub async fn checkpoint_worktree_changes(&self, worktree_path: &Path, message: &str) -> LokiroResult<Option<String>> {
        stage_and_commit_worktree(worktree_path, message, "lokiro(checkpoint): save partial worktree progress", "Lokiro Checkpoint", "lokiro-checkpoint@local", true).await
    }

    /// Adopts preserved worktree/branch progress from a prior stalled/interrupted run when available,
    /// falling back to a fresh worktree from `base_ref`. Returns `(WorktreeInfo, resumed_from_prior)`.
    pub async fn adopt_or_create_worktree(
        &self, repo_root: &Path, run_id: &str, task_id: &str,
        prior_worktree_path: Option<&Path>, prior_branch: Option<&str>, base_ref: Option<&str>,
    ) -> LokiroResult<(WorktreeInfo, bool)> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let (target_wt, target_branch) = worktree_slot(&clean_root, run_id, task_id);
        let task_short = short_id(task_id);
        let (mut prior_head_sha, mut prior_checked_out_branch) = (None, None);

        if let Some(raw_prior_wt) = prior_worktree_path {
            let clean_prior = strip_windows_verbatim_prefix(raw_prior_wt);
            if is_git_worktree(&clean_prior) {
                let _ = self.checkpoint_worktree_changes(&clean_prior, &format!("lokiro(checkpoint): preserve partial progress before resuming {task_short}")).await?;
                (prior_head_sha, prior_checked_out_branch) = tokio::join!(head_sha(&clean_prior), current_branch(&clean_prior));
                if clean_prior == target_wt {
                    let branch = prior_checked_out_branch.or_else(|| prior_branch.and_then(non_empty_trimmed).map(ToString::to_string)).unwrap_or(target_branch);
                    return Ok((WorktreeInfo { repo_root: clean_root, worktree_path: clean_prior, branch, base_ref: resolve_base_ref(base_ref) }, true));
                }
            }
        }

        let mut candidates = Vec::new();
        for c in [prior_branch.and_then(non_empty_trimmed).map(ToString::to_string), prior_checked_out_branch, prior_head_sha].into_iter().flatten() { push_unique(&mut candidates, c); }
        for candidate in candidates {
            if local_branch_exists(&clean_root, &candidate).await || run_git_ok(&clean_root, &["rev-parse", "--verify", "--quiet", &format!("{candidate}^{{commit}}")]).await {
                return Ok((self.create_worktree(&clean_root, run_id, task_id, Some(&candidate)).await?, true));
            }
        }
        Ok((self.create_worktree(&clean_root, run_id, task_id, base_ref).await?, false))
    }

    /// Captures commits ahead, recent subjects, changed files, and diff stat relative to `target_branch`.
    pub async fn describe_resume_state(&self, worktree_path: &Path, target_branch: &str) -> LokiroResult<WorktreeResumeState> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let target = non_empty_trimmed(target_branch).unwrap_or("HEAD");
        if !is_git_worktree(&clean_wt) {
            return Ok(WorktreeResumeState { target_branch: target.to_string(), ..WorktreeResumeState::default() });
        }

        let (branch, head_sha, target_valid, scan_res) = tokio::join!(
            current_branch(&clean_wt),
            head_sha(&clean_wt),
            async { local_branch_exists(&clean_wt, target).await || run_git_ok(&clean_wt, &["rev-parse", "--verify", "--quiet", target]).await },
            scan_working_tree(&clean_wt, None, false),
        );
        let (mut changed_files, untracked_files, mut has_uncommitted_changes) = scan_res.unwrap_or_default();
        if !has_uncommitted_changes { has_uncommitted_changes = !run_git_ok(&clean_wt, &["diff", "--quiet", "HEAD"]).await; }

        let (mut commits_ahead, mut recent_commit_subjects, mut diff_stat) = (0u64, Vec::new(), String::new());
        if target_valid {
            let rev_range = format!("{target}..HEAD");
            let count_args = ["rev-list", "--count", rev_range.as_str()];
            let log_args = with_uncached_prefix(&["log", "-n", "10", "--format=%s", &rev_range]);
            let (names_args, stat_args) = (["diff", "--name-only", target], ["diff", "--stat", target]);
            let (count_res, log_res, diff_names, stat_res) = tokio::join!(
                run_git_stdout(&clean_wt, &count_args),
                run_git_opt_stdout(&clean_wt, &log_args),
                run_git_lines(&clean_wt, &names_args, true),
                run_git_raw_uncached(&clean_wt, &stat_args),
            );
            if let Ok(text) = count_res { commits_ahead = text.parse::<u64>().unwrap_or(0); }
            if commits_ahead > 0 && let Some(subjects) = log_res {
                recent_commit_subjects.extend(subjects.lines().filter_map(non_empty_trimmed).map(ToString::to_string));
            }
            for p in diff_names { push_unique(&mut changed_files, p); }
            if let Ok(out) = stat_res && out.status.success() { diff_stat = String::from_utf8_lossy(&out.stdout).trim_end().to_string(); }
        } else {
            let summary = self.capture_diff_summary(&clean_wt).await?;
            for f in summary.changed_files { push_unique(&mut changed_files, f); }
            diff_stat = summary.stat;
        }
        append_untracked_stat(&mut diff_stat, &untracked_files, true);
        Ok(WorktreeResumeState { branch, head_sha, target_branch: target.to_string(), commits_ahead, recent_commit_subjects, changed_files, diff_stat, has_uncommitted_changes })
    }

    /// Captures changed files, `git diff --stat`, and a bounded unified patch from `worktree_path`.
    pub async fn capture_diff_summary(&self, worktree_path: &Path) -> LokiroResult<DiffSummary> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let has_head = head_sha(&clean_wt).await.is_some();
        let tracked_args: &[&str] = if has_head { &["diff", "HEAD", "--name-only"] } else { &["diff", "--name-only"] };
        let (changed_files, untracked_files, _) = scan_working_tree(&clean_wt, Some(tracked_args), true).await?;
        let has_tracked_changes = changed_files.iter().any(|p| !untracked_files.contains(p));

        let (mut stat, mut patch, mut cut_short) = if has_tracked_changes {
            let stat_args: &[&str] = if has_head { &["diff", "HEAD", "--stat"] } else { &["diff", "--stat"] };
            let diff_full = with_uncached_prefix(if has_head { &["diff", "HEAD"] } else { &["diff"] });
            let (stat_res, diff_res) = tokio::join!(run_git_checked_uncached(&clean_wt, stat_args), run_git_bounded(&clean_wt, &diff_full, self.max_patch_bytes));
            let (stat_out, (diff_patch, diff_cut)) = (stat_res?, diff_res?);
            (String::from_utf8_lossy(&stat_out.stdout).trim_end().to_string(), diff_patch, diff_cut)
        } else { (String::new(), String::new(), false) };

        append_untracked_stat(&mut stat, &untracked_files, false);
        for uf in &untracked_files {
            if cut_short || patch.len() > self.max_patch_bytes { cut_short = true; break; }
            let (synthetic, file_cut) = render_untracked_patch(&clean_wt.join(uf), uf, self.max_patch_bytes.saturating_sub(patch.len())).await;
            if !synthetic.is_empty() {
                if !patch.is_empty() && !patch.ends_with('\n') { patch.push('\n'); }
                patch.push_str(&synthetic);
            }
            if file_cut { cut_short = true; break; }
        }
        let (patch, truncated) = truncate_utf8_with_marker_forced(&patch, self.max_patch_bytes, cut_short);
        Ok(DiffSummary { changed_files, stat, patch, truncated })
    }

    /// Stages and commits all pending changes in `worktree_path`. Returns `None` if working tree is clean.
    pub async fn commit_worktree_changes(&self, worktree_path: &Path, message: &str) -> LokiroResult<Option<String>> {
        stage_and_commit_worktree(worktree_path, message, "lokiro: commit worktree changes", "Lokiro Worker", "lokiro-worker@local", false).await
    }

    /// Returns workspace-relative paths with uncommitted modifications or untracked files (excluding `.lokiro/`).
    pub async fn list_dirty_paths(&self, repo_root: &Path) -> Vec<String> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        if !clean_root.join(".git").exists() { return Vec::new(); }
        scan_working_tree(&clean_root, Some(&["diff", "HEAD", "--name-only"]), false)
            .await
            .map_or_else(|_| Vec::new(), |(paths, _, _)| paths.into_iter().filter(|p| p != ".lokiro" && !p.starts_with(".lokiro/")).collect())
    }

    /// Returns `true` if `branch` has at least one commit ahead of `target_branch`.
    pub async fn has_commits_ahead(&self, repo_root: &Path, branch: &str, target_branch: &str) -> bool {
        run_git_raw(&strip_windows_verbatim_prefix(repo_root), &["merge-base", "--is-ancestor", branch, target_branch]).await.is_ok_and(|o| o.status.code() == Some(1))
    }
    /// Returns `true` if `branch` is already an ancestor of `target_branch`.
    pub async fn is_branch_merged_into(&self, repo_root: &Path, branch: &str, target_branch: &str) -> bool {
        run_git_ok(&strip_windows_verbatim_prefix(repo_root), &["merge-base", "--is-ancestor", branch, target_branch]).await
    }
    /// Returns `true` if `target_branch` is already an ancestor of `HEAD` inside `worktree_path`.
    pub async fn is_target_merged_into_worktree(&self, worktree_path: &Path, target_branch: &str) -> bool {
        run_git_ok(&strip_windows_verbatim_prefix(worktree_path), &["merge-base", "--is-ancestor", target_branch, "HEAD"]).await
    }

    /// Merges `branch` into `target_branch` in `repo_root` and returns either commit metadata
    /// or structured [`MergeConflictDetails`] while keeping `repo_root` clean on conflict.
    pub async fn merge_worktree_to_base_detailed(&self, repo_root: &Path, branch: &str, target_branch: &str) -> LokiroResult<MergeWorktreeOutcome> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let target_ref = format!("refs/heads/{target_branch}");
        let cur_branch = current_branch(&clean_root).await;
        let head_err = |phase: &str| LokiroError::Runtime(format!("git rev-parse --verify HEAD returned empty SHA {phase} '{branch}' into '{target_branch}'"));

        let target_ref_sha = match run_git_opt_stdout(&clean_root, &["rev-parse", "--verify", &target_ref]).await {
            Some(sha) => Some(sha),
            None => run_git_opt_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await,
        };
        let branch_head_sha = run_git_opt_stdout(&clean_root, &["rev-parse", "--verify", branch]).await;
        let merge_base_sha = match target_ref_sha.as_deref() {
            Some(t) => run_git_opt_stdout(&clean_root, &["merge-base", t, branch]).await,
            None => run_git_opt_stdout(&clean_root, &["merge-base", target_branch, branch]).await,
        };
        let already_merged = match (&merge_base_sha, &branch_head_sha) {
            (Some(mb), Some(bh)) => mb == bh,
            _ => self.is_branch_merged_into(&clean_root, branch, target_branch).await,
        };
        if already_merged {
            let merge_sha = match target_ref_sha {
                Some(sha) => sha,
                None => run_git_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await.map_err(|_| head_err("for already-merged"))?,
            };
            return Ok(MergeWorktreeOutcome::Merged { merge_sha, merged_files: Vec::new(), branch_head_sha });
        }

        let merge_msg = format!("Merge lokiro worktree branch {branch}");
        if cur_branch.as_deref() != Some(target_branch)
            && let Err(checkout_err) = run_git_checked(&clean_root, &["checkout", target_branch]).await
        {
            let checked_out_elsewhere = list_git_worktrees_porcelain(&clean_root).await.unwrap_or_default().iter().any(|wt| wt.branch.as_deref() == Some(target_branch));
            if !checked_out_elsewhere && let Some(c0) = target_ref_sha.clone() {
                let tmp_wt = create_detached_merge_worktree(&clean_root, &c0, "checkout").await?;
                let res = async {
                    let merge_res = run_git_raw(&tmp_wt, &["merge", "--no-ff", branch, "-m", &merge_msg]).await?;
                    if !merge_res.status.success() {
                        let unmerged_paths = list_unmerged_paths(&tmp_wt).await;
                        let raw_output = combine_git_output(&merge_res);
                        if unmerged_paths.is_empty() {
                            return Err(LokiroError::Conflict(format!("merge conflict merging '{branch}' into '{target_branch}': {raw_output}")));
                        }
                        let details = build_branch_conflict_details(&tmp_wt, branch, target_branch, merge_base_sha.clone(), Some(c0.clone()), branch_head_sha.clone(), unmerged_paths, raw_output).await;
                        return Ok(MergeWorktreeOutcome::Conflict(details));
                    }
                    let merge_sha = head_sha_required(&tmp_wt).await.map_err(|_| head_err("after detached merging"))?;
                    let merged_files = list_merged_files(&tmp_wt, Some(&c0), &merge_sha).await;
                    run_git_checked(&clean_root, &["update-ref", &target_ref, &merge_sha, &c0]).await?;
                    Ok(MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha: branch_head_sha.clone() })
                }.await;
                let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &tmp_wt).await;
                return res;
            }
            return Err(checkout_err);
        }

        let target_head_sha = run_git_opt_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await.or(target_ref_sha);
        let merge_base_sha = run_git_opt_stdout(&clean_root, &["merge-base", "HEAD", branch]).await.or(merge_base_sha);
        let merge_res = run_git_raw(&clean_root, &["merge", "--no-ff", branch, "-m", &merge_msg]).await?;
        if !merge_res.status.success() {
            let unmerged_paths = list_unmerged_paths(&clean_root).await;
            let raw_output = combine_git_output(&merge_res);
            if unmerged_paths.is_empty() {
                abort_merge_if_in_progress(&clean_root).await;
                let dirty_paths = self.list_dirty_paths(&clean_root).await;
                if (is_local_working_tree_merge_blocker(&raw_output) || !dirty_paths.is_empty())
                    && let Some(c0) = target_head_sha.clone()
                {
                    return self.merge_with_dirty_working_tree(
                        &clean_root, branch, target_branch, &c0, merge_base_sha, branch_head_sha, dirty_paths, &merge_msg, raw_output,
                    ).await;
                }
                return Err(LokiroError::Conflict(format!("merge conflict merging '{branch}' into '{target_branch}': {raw_output}")));
            }
            let details = build_branch_conflict_details(&clean_root, branch, target_branch, merge_base_sha, target_head_sha, branch_head_sha, unmerged_paths, raw_output).await;
            abort_merge_if_in_progress(&clean_root).await;
            return Ok(MergeWorktreeOutcome::Conflict(details));
        }

        let merge_sha = run_git_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await.map_err(|_| head_err("after merging"))?;
        let merged_files = list_merged_files(&clean_root, target_head_sha.as_deref(), &merge_sha).await;
        Ok(MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha })
    }

    #[allow(clippy::too_many_arguments)]
    async fn merge_with_dirty_working_tree(
        &self, clean_root: &Path, branch: &str, target_branch: &str, target_head_sha: &str,
        merge_base_sha: Option<String>, branch_head_sha: Option<String>, dirty_paths: Vec<String>,
        merge_msg: &str, raw_output: String,
    ) -> LokiroResult<MergeWorktreeOutcome> {
        let tmp_wt = create_detached_merge_worktree(clean_root, target_head_sha, "probe").await?;
        let result = async {
            let merge_res = run_git_raw(&tmp_wt, &["merge", "--no-ff", branch, "-m", merge_msg]).await?;
            if !merge_res.status.success() {
                let wt_unmerged = list_unmerged_paths(&tmp_wt).await;
                let wt_raw = combine_git_output(&merge_res);
                if wt_unmerged.is_empty() {
                    return Err(LokiroError::Conflict(format!("merge conflict merging '{branch}' into '{target_branch}': {wt_raw}")));
                }
                let details = build_branch_conflict_details(
                    &tmp_wt, branch, target_branch, merge_base_sha.clone(), Some(target_head_sha.to_string()), branch_head_sha.clone(), wt_unmerged, wt_raw,
                ).await;
                return Ok(MergeWorktreeOutcome::Conflict(details));
            }

            let merge_sha = head_sha_required(&tmp_wt).await?;
            let merged_files = list_merged_files(&tmp_wt, Some(target_head_sha), &merge_sha).await;
            let colliding_paths = compute_colliding_paths(&merged_files, &dirty_paths, &raw_output);
            let mut reconciled: HashMap<String, Option<Vec<u8>>> = HashMap::with_capacity(colliding_paths.len());
            let mut conflicted_files: Vec<ConflictedFileInfo> = Vec::new();
            let mut conflicted_paths: Vec<String> = Vec::new();

            for rel in &colliding_paths {
                let base_bytes = git_show_blob(clean_root, target_head_sha, rel).await;
                let theirs_bytes = git_show_blob(clean_root, &merge_sha, rel).await;
                let local_bytes = read_optional_file_bytes(&clean_root.join(rel)).await;
                let (merged_opt, has_conflict) = three_way_merge_local_file(
                    rel, branch, base_bytes.as_deref(), local_bytes.as_deref(), theirs_bytes.as_deref(),
                ).await?;
                if has_conflict {
                    let excerpt = if let Some(ref bytes) = merged_opt {
                        let wt_file = tmp_wt.join(rel);
                        if let Some(parent) = wt_file.parent() { let _ = tokio::fs::create_dir_all(parent).await; }
                        if tokio::fs::write(&wt_file, bytes).await.is_ok() {
                            read_conflict_excerpt(&wt_file).await
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    };
                    conflicted_paths.push(rel.clone());
                    conflicted_files.push(ConflictedFileInfo { path: rel.clone(), target_commits: Vec::new(), conflict_excerpt: excerpt });
                }
                reconciled.insert(rel.clone(), merged_opt);
            }

            if conflicted_files.is_empty() {
                apply_merge_commit_with_reconciled_local_files(clean_root, target_branch, &merge_sha, &colliding_paths, &reconciled).await?;
                return Ok(MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha: branch_head_sha.clone() });
            }

            let local_diff_excerpt = capture_local_diff_excerpt(clean_root, &conflicted_paths, 16 * 1024).await;
            Ok(MergeWorktreeOutcome::Conflict(MergeConflictDetails {
                branch: branch.to_string(),
                target_branch: target_branch.to_string(),
                merge_base_sha,
                target_head_sha: Some(target_head_sha.to_string()),
                branch_head_sha,
                conflicted_files,
                raw_output,
                conflict_kind: MergeConflictKind::LocalWorkingTree,
                local_diff_excerpt: Some(local_diff_excerpt),
            }))
        }.await;
        let _ = self.cleanup_local_wip_conflict_worktree(clean_root, &tmp_wt).await;
        result
    }

    /// Prepares an isolated detached worktree under `.lokiro/merge_worktrees/` containing the merged
    /// result of `target_branch` + `branch` with 3-way conflict markers against local uncommitted edits.
    pub async fn prepare_local_wip_conflict_worktree(
        &self, repo_root: &Path, branch: &str, target_branch: &str, run_id: &str, task_id: &str,
    ) -> LokiroResult<LocalWipPrepOutcome> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let target_ref = format!("refs/heads/{target_branch}");
        let expected_target_head_sha = match run_git_opt_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await {
            Some(sha) => sha,
            None => run_git_stdout(&clean_root, &["rev-parse", "--verify", &target_ref]).await?,
        };
        let branch_head_sha = run_git_opt_stdout(&clean_root, &["rev-parse", "--verify", branch]).await;
        let merge_base_sha = run_git_opt_stdout(&clean_root, &["merge-base", &expected_target_head_sha, branch]).await;
        let already_merged = match (&merge_base_sha, &branch_head_sha) {
            (Some(mb), Some(bh)) => mb == bh,
            _ => self.is_branch_merged_into(&clean_root, branch, target_branch).await,
        };
        if already_merged {
            return Ok(LocalWipPrepOutcome::AlreadyMerged { merge_sha: expected_target_head_sha, branch_head_sha });
        }

        let prefix = format!("local-{}-{}", short_id(run_id), short_id(task_id));
        let local_wt = create_detached_merge_worktree(&clean_root, &expected_target_head_sha, &prefix).await?;
        let merge_msg = format!("Merge lokiro worktree branch {branch}");
        let merge_res = run_git_raw(&local_wt, &["merge", "--no-ff", branch, "-m", &merge_msg]).await?;
        if !merge_res.status.success() {
            let wt_unmerged = list_unmerged_paths(&local_wt).await;
            let wt_raw = combine_git_output(&merge_res);
            if wt_unmerged.is_empty() {
                let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &local_wt).await;
                return Err(LokiroError::Conflict(format!("merge conflict merging '{branch}' into '{target_branch}': {wt_raw}")));
            }
            let details = build_branch_conflict_details(
                &local_wt, branch, target_branch, merge_base_sha, Some(expected_target_head_sha), branch_head_sha, wt_unmerged, wt_raw,
            ).await;
            let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &local_wt).await;
            return Ok(LocalWipPrepOutcome::BranchConflict(details));
        }

        let prep_res = async {
            let merge_commit_sha = head_sha_required(&local_wt).await?;
            let merged_files = list_merged_files(&local_wt, Some(&expected_target_head_sha), &merge_commit_sha).await;
            let dirty_paths = self.list_dirty_paths(&clean_root).await;
            let colliding_paths = compute_colliding_paths(&merged_files, &dirty_paths, "");
            let mut local_snapshots = HashMap::with_capacity(colliding_paths.len());
            let mut conflicted_paths = Vec::new();

            for rel in &colliding_paths {
                let local_path = clean_root.join(rel);
                local_snapshots.insert(rel.clone(), hash_file_snapshot(&local_path).await);
                let base_bytes = git_show_blob(&clean_root, &expected_target_head_sha, rel).await;
                let theirs_bytes = git_show_blob(&clean_root, &merge_commit_sha, rel).await;
                let local_bytes = read_optional_file_bytes(&local_path).await;
                let (merged_opt, has_conflict) = three_way_merge_local_file(
                    rel, branch, base_bytes.as_deref(), local_bytes.as_deref(), theirs_bytes.as_deref(),
                ).await?;
                let wt_file = local_wt.join(rel);
                match merged_opt {
                    Some(bytes) => {
                        if let Some(parent) = wt_file.parent() { tokio::fs::create_dir_all(parent).await.map_err(|e| LokiroError::Runtime(format!("failed to create dir {}: {e}", parent.display())))?; }
                        tokio::fs::write(&wt_file, bytes).await.map_err(|e| LokiroError::Runtime(format!("failed to write merged file {}: {e}", wt_file.display())))?;
                    }
                    None => {
                        let _ = tokio::fs::remove_file(&wt_file).await;
                    }
                }
                if has_conflict { conflicted_paths.push(rel.clone()); }
            }

            let excerpt_paths = if conflicted_paths.is_empty() { &colliding_paths } else { &conflicted_paths };
            let local_diff_excerpt = capture_local_diff_excerpt(&clean_root, excerpt_paths, 16 * 1024).await;
            Ok(LocalWipPrepOutcome::Prepared(PreparedLocalWipConflict {
                repo_root: clean_root.clone(),
                worktree_path: local_wt.clone(),
                branch: branch.to_string(),
                target_branch: target_branch.to_string(),
                expected_target_head_sha,
                branch_head_sha,
                merge_commit_sha,
                merged_files,
                colliding_paths,
                conflicted_paths,
                local_snapshots,
                local_diff_excerpt,
            }))
        }.await;
        if prep_res.is_err() {
            let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &local_wt).await;
        }
        prep_res
    }

    /// Applies resolved files from a [`PreparedLocalWipConflict`] onto `repo_root` (caller holds `repo_lock`).
    pub async fn apply_resolved_local_wip_conflict(&self, prepared: &PreparedLocalWipConflict) -> LokiroResult<LocalWipApplyOutcome> {
        let clean_root = strip_windows_verbatim_prefix(&prepared.repo_root);
        let mut changed_paths = Vec::new();
        for rel in &prepared.colliding_paths {
            let expected_hash = prepared.local_snapshots.get(rel).and_then(|v| v.as_deref());
            let actual_hash = hash_file_snapshot(&clean_root.join(rel)).await;
            if actual_hash.as_deref() != expected_hash {
                changed_paths.push(rel.clone());
            }
        }
        if !changed_paths.is_empty() {
            return Ok(LocalWipApplyOutcome::LocalFilesChanged { changed_paths });
        }

        let cur_head = head_sha(&clean_root).await;
        let mut rebase_wt: Option<PathBuf> = None;
        let (effective_merge_sha, effective_merged_files) = if cur_head.as_deref() == Some(prepared.expected_target_head_sha.as_str()) {
            (prepared.merge_commit_sha.clone(), prepared.merged_files.clone())
        } else if let Some(new_head) = cur_head {
            let diff_range = format!("{}..{}", prepared.expected_target_head_sha, new_head);
            let advanced_files = run_git_lines(&clean_root, &["diff", "--name-only", &diff_range], true).await;
            let has_overlap = advanced_files.iter().any(|f| prepared.colliding_paths.iter().any(|c| paths_eq_platform(f, c)));
            if has_overlap {
                return Ok(LocalWipApplyOutcome::StaleTargetHead { expected: prepared.expected_target_head_sha.clone(), actual: Some(new_head) });
            }
            let rwt = create_detached_merge_worktree(&clean_root, &new_head, "reapply").await?;
            let merge_msg = format!("Merge lokiro worktree branch {}", prepared.branch);
            let merge_res = run_git_raw(&rwt, &["merge", "--no-ff", &prepared.branch, "-m", &merge_msg]).await?;
            if !merge_res.status.success() {
                let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &rwt).await;
                return Ok(LocalWipApplyOutcome::StaleTargetHead { expected: prepared.expected_target_head_sha.clone(), actual: Some(new_head) });
            }
            let new_merge_sha = match head_sha_required(&rwt).await {
                Ok(sha) => sha,
                Err(_) => {
                    let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &rwt).await;
                    return Ok(LocalWipApplyOutcome::StaleTargetHead { expected: prepared.expected_target_head_sha.clone(), actual: Some(new_head) });
                }
            };
            let mut blobs_match = true;
            for rel in &prepared.colliding_paths {
                let old_blob = git_show_blob(&clean_root, &prepared.merge_commit_sha, rel).await;
                let new_blob = git_show_blob(&clean_root, &new_merge_sha, rel).await;
                if old_blob != new_blob { blobs_match = false; break; }
            }
            if !blobs_match {
                let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &rwt).await;
                return Ok(LocalWipApplyOutcome::StaleTargetHead { expected: prepared.expected_target_head_sha.clone(), actual: Some(new_head) });
            }
            let files = list_merged_files(&rwt, Some(&new_head), &new_merge_sha).await;
            rebase_wt = Some(rwt);
            (new_merge_sha, files)
        } else {
            return Ok(LocalWipApplyOutcome::StaleTargetHead { expected: prepared.expected_target_head_sha.clone(), actual: None });
        };

        let mut resolved_map: HashMap<String, Option<Vec<u8>>> = HashMap::with_capacity(prepared.colliding_paths.len());
        for rel in &prepared.colliding_paths {
            resolved_map.insert(rel.clone(), read_optional_file_bytes(&prepared.worktree_path.join(rel)).await);
        }

        let apply_res = apply_merge_commit_with_reconciled_local_files(
            &clean_root, &prepared.target_branch, &effective_merge_sha, &prepared.colliding_paths, &resolved_map,
        ).await;
        if let Some(rwt) = rebase_wt {
            let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &rwt).await;
        }
        apply_res?;
        let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &prepared.worktree_path).await;
        Ok(LocalWipApplyOutcome::Merged {
            merge_sha: effective_merge_sha,
            merged_files: effective_merged_files,
            branch_head_sha: prepared.branch_head_sha.clone(),
        })
    }

    /// Removes a transient detached merge worktree under `.lokiro/merge_worktrees/`.
    pub async fn cleanup_local_wip_conflict_worktree(&self, repo_root: &Path, worktree_path: &Path) -> LokiroResult<()> {
        let (clean_root, clean_wt) = (strip_windows_verbatim_prefix(repo_root), strip_windows_verbatim_prefix(worktree_path));
        let wt_str = path_for_git(&clean_wt)?;
        if !run_git_raw(&clean_root, &["worktree", "remove", "--force", &wt_str]).await?.status.success() {
            if clean_wt.exists() { remove_dir_all_with_retry(&clean_wt).await?; }
            let _ = run_git_raw(&clean_root, &["worktree", "prune"]).await;
        }
        let merge_root = merge_worktrees_root(&clean_root);
        if merge_root.is_dir() && is_dir_empty(&merge_root).await {
            let _ = tokio::fs::remove_dir(&merge_root).await;
        }
        Ok(())
    }

    /// Best-effort cleanup of orphaned detached merge worktrees under `.lokiro/merge_worktrees/`
    /// (called only at startup recovery when no conflict resolutions are in flight).
    pub async fn cleanup_orphaned_merge_worktrees(&self, repo_root: &Path) {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let merge_root = merge_worktrees_root(&clean_root);
        if !merge_root.is_dir() { return; }
        for path in list_immediate_subdirs(&merge_root).await {
            let _ = self.cleanup_local_wip_conflict_worktree(&clean_root, &path).await;
        }
        if is_dir_empty(&merge_root).await {
            let _ = tokio::fs::remove_dir(&merge_root).await;
        }
    }

    /// Merges `branch` into `target_branch` in `repo_root` and returns the resulting commit SHA.
    pub async fn merge_worktree_to_base(&self, repo_root: &Path, branch: &str, target_branch: &str) -> LokiroResult<String> {
        match self.merge_worktree_to_base_detailed(repo_root, branch, target_branch).await? {
            MergeWorktreeOutcome::Merged { merge_sha, .. } => Ok(merge_sha),
            MergeWorktreeOutcome::Conflict(d) => Err(LokiroError::Conflict(format!("merge conflict merging '{branch}' into '{target_branch}': {}", d.raw_output))),
        }
    }

    /// Starts an isolated merge of `target_branch` inside `worktree_path` without committing so
    /// conflicting agents can resolve conflict markers inside the task's worktree.
    pub async fn prepare_conflict_resolution_worktree(&self, worktree_path: &Path, target_branch: &str) -> LokiroResult<Vec<String>> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        if !is_merge_in_progress(&clean_wt).await && self.is_target_merged_into_worktree(&clean_wt, target_branch).await {
            let candidates = list_worktree_changed_vs_target_paths(&clean_wt, target_branch).await;
            return self.find_remaining_conflict_markers(&clean_wt, &candidates).await;
        }
        if !is_merge_in_progress(&clean_wt).await && !self.list_dirty_paths(&clean_wt).await.is_empty() {
            self.checkpoint_worktree_changes(&clean_wt, "lokiro(checkpoint): save uncommitted worktree edits before conflict resolution").await?;
        }
        abort_merge_if_in_progress(&clean_wt).await;
        let out = run_git_raw(&clean_wt, &["merge", "--no-commit", "--no-ff", target_branch]).await?;
        let unmerged = list_unmerged_paths(&clean_wt).await;
        if !out.status.success() && unmerged.is_empty() {
            return Err(LokiroError::Runtime(format!(
                "failed to prepare conflict resolution in {}: {} {}",
                clean_wt.display(), String::from_utf8_lossy(&out.stdout).trim(), String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(unmerged)
    }

    /// Best-effort abort of any in-progress merge inside `worktree_path`.
    pub async fn abort_worktree_merge(&self, worktree_path: &Path) -> LokiroResult<()> {
        abort_merge_if_in_progress(&strip_windows_verbatim_prefix(worktree_path)).await;
        Ok(())
    }

    /// Scans `paths` and currently unmerged files inside `worktree_path` for remaining Git conflict markers.
    pub async fn find_remaining_conflict_markers(&self, worktree_path: &Path, paths: &[String]) -> LokiroResult<Vec<String>> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let mut check_paths = list_unmerged_paths(&clean_wt).await;
        for p in paths { push_unique(&mut check_paths, p.clone()); }
        let mut remaining = Vec::new();
        for rel in check_paths { if file_has_conflict_markers(&clean_wt.join(&rel)).await { remaining.push(rel); } }
        Ok(remaining)
    }

    /// Stages resolved files inside `worktree_path` and commits the merge resolution, returning `HEAD` SHA.
    pub async fn commit_conflict_resolution(&self, worktree_path: &Path, message: &str) -> LokiroResult<String> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let has_merge_head = is_merge_in_progress(&clean_wt).await;
        run_git_checked(&clean_wt, &["add", "-A"]).await?;
        if has_merge_head || !run_git_ok(&clean_wt, &["diff", "--cached", "--quiet"]).await {
            run_git_checked(&clean_wt, &["commit", "-m", message]).await?;
        }
        run_git_stdout(&clean_wt, &["rev-parse", "--verify", "HEAD"]).await
    }

    /// Captures a bounded unified diff of `paths` in `worktree_path` against `target_branch`.
    pub async fn capture_conflict_resolution_diff(&self, worktree_path: &Path, target_branch: &str, paths: &[String]) -> LokiroResult<String> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let mut args = with_uncached_prefix(&["diff", target_branch]);
        if !paths.is_empty() { args.push("--"); args.extend(paths.iter().map(String::as_str)); }
        let (text, cut_short) = run_git_bounded(&clean_wt, &args, self.max_patch_bytes).await?;
        Ok(truncate_utf8_with_marker_forced(&text, self.max_patch_bytes, cut_short).0)
    }

    /// Removes the worktree directory (safely on Windows and Unix) and optionally deletes `branch`.
    pub async fn cleanup_worktree(&self, repo_root: &Path, worktree_path: &Path, branch: Option<&str>) -> LokiroResult<()> {
        let (clean_root, clean_wt) = (strip_windows_verbatim_prefix(repo_root), strip_windows_verbatim_prefix(worktree_path));
        let wt_str = path_for_git(&clean_wt)?;
        if !run_git_raw(&clean_root, &["worktree", "remove", "--force", &wt_str]).await?.status.success() {
            if clean_wt.exists() { remove_dir_all_with_retry(&clean_wt).await?; }
            let _ = run_git_checked(&clean_root, &["worktree", "prune"]).await;
        }
        try_remove_empty_run_parent(&clean_root, &clean_wt).await;
        if let Some(branch_name) = branch && local_branch_exists(&clean_root, branch_name).await {
            run_git_checked(&clean_root, &["branch", "-D", branch_name]).await?;
        }
        Ok(())
    }

    /// Cleans up all worktrees created under `.lokiro/worktrees/<run_short>`.
    pub async fn cleanup_run_worktrees(&self, repo_root: &Path, run_id: &str) -> LokiroResult<()> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let run_short = short_id(run_id);
        let run_dir = worktrees_root(&clean_root).join(&run_short);
        if !run_dir.exists() { return Ok(()); }
        for path in list_subdirs_checked(&run_dir).await? {
            let task_short = path.file_name().unwrap_or_default().to_string_lossy();
            self.cleanup_worktree(&clean_root, &path, Some(&format!("lokiro/{run_short}/{task_short}"))).await?;
        }
        let _ = tokio::fs::remove_dir(&run_dir).await;
        Ok(())
    }

    /// Lists all Lokiro-managed worktrees under `<repo_root>/.lokiro/worktrees/` and any local `lokiro/*` branches.
    pub async fn list_lokiro_worktrees(&self, repo_root: &Path) -> LokiroResult<Vec<ManagedWorktreeEntry>> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let (wt_root, is_git) = (worktrees_root(&clean_root), clean_root.join(".git").exists());
        let root_keys = candidate_path_keys(&wt_root).await;
        let (mut entries, mut idx_by_key): (Vec<ManagedWorktreeEntry>, HashMap<String, usize>) = (Vec::new(), HashMap::new());

        if is_git {
            for wt in list_git_worktrees_porcelain(&clean_root).await? {
                if paths_refer_to_same_location(&wt.path, &clean_root).await { continue; }
                let Some(rel) = relative_under_worktrees_root(&wt.path, &root_keys).await else { continue; };
                let (mut run_short, mut task_short) = parse_rel_worktree_ids(&rel);
                if (run_short.is_none() || task_short.is_none()) && let Some(ref b) = wt.branch {
                    let (b_run, b_task) = parse_lokiro_branch_ids(b);
                    run_short = run_short.or(b_run);
                    task_short = task_short.or(b_task);
                }
                let (path_exists, keys) = (wt.path.exists(), candidate_path_keys(&wt.path).await);
                insert_indexed_entry(&mut entries, &mut idx_by_key, keys, ManagedWorktreeEntry {
                    run_short, task_short, worktree_path: Some(wt.path), branch: wt.branch, head_sha: wt.head_sha,
                    registered: true, path_exists, branch_exists: false, prunable: wt.prunable, locked: wt.locked,
                });
            }
        }

        for run_dir in list_immediate_subdirs(&wt_root).await {
            let Some(run_name) = run_dir.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue; };
            for task_path in list_immediate_subdirs(&run_dir).await {
                let Some(task_name) = task_path.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue; };
                let keys = candidate_path_keys(&task_path).await;
                if let Some(&idx) = keys.iter().find_map(|k| idx_by_key.get(k)) {
                    let e = &mut entries[idx];
                    e.path_exists = true;
                    e.run_short.get_or_insert_with(|| run_name.clone());
                    e.task_short.get_or_insert(task_name);
                    continue;
                }
                let branch = if task_path.join(".git").exists() { current_branch(&task_path).await } else { None };
                insert_indexed_entry(&mut entries, &mut idx_by_key, keys, ManagedWorktreeEntry {
                    run_short: Some(run_name.clone()), task_short: Some(task_name), worktree_path: Some(task_path),
                    branch, head_sha: None, registered: false, path_exists: true, branch_exists: false, prunable: false, locked: false,
                });
            }
        }

        if is_git {
            for (branch_name, sha) in list_lokiro_branches(&clean_root).await? {
                let (b_run, b_task) = parse_lokiro_branch_ids(&branch_name);
                let matched = entries.iter().position(|e| e.branch.as_deref() == Some(branch_name.as_str())).or_else(|| {
                    if b_run.is_some() && b_task.is_some() { entries.iter().position(|e| e.branch.is_none() && e.run_short == b_run && e.task_short == b_task) } else { None }
                });
                if let Some(idx) = matched {
                    let e = &mut entries[idx];
                    e.branch = Some(branch_name);
                    e.branch_exists = true;
                    e.head_sha.get_or_insert(sha);
                } else {
                    entries.push(ManagedWorktreeEntry {
                        run_short: b_run, task_short: b_task, worktree_path: None, branch: Some(branch_name), head_sha: Some(sha),
                        registered: false, path_exists: false, branch_exists: true, prunable: false, locked: false,
                    });
                }
            }
        }

        entries.sort_by(|a, b| a.run_short.cmp(&b.run_short).then_with(|| a.task_short.cmp(&b.task_short)).then_with(|| a.branch.cmp(&b.branch)).then_with(|| a.worktree_path.cmp(&b.worktree_path)));
        Ok(entries)
    }

    /// Lists empty `<run_short>` directories currently present under `<repo_root>/.lokiro/worktrees/`.
    pub async fn list_empty_run_dirs(&self, repo_root: &Path) -> LokiroResult<Vec<PathBuf>> {
        let mut empty = Vec::new();
        for dir in list_subdirs_checked(&worktrees_root(&strip_windows_verbatim_prefix(repo_root))).await? {
            if is_dir_empty(&dir).await { empty.push(dir); }
        }
        Ok(empty)
    }

    /// Safely inspects and prunes unprotected stale `.lokiro/worktrees/*` directories, empty run
    /// directories, and orphaned `lokiro/*` Git branches, running `git worktree prune` afterward.
    pub async fn prune_stale_worktrees(
        &self, repo_root: &Path, protected_branches: &HashSet<String>, protected_paths: &HashSet<PathBuf>, dry_run: bool,
    ) -> LokiroResult<PruneWorktreesReport> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let (wt_root, is_git) = (worktrees_root(&clean_root), clean_root.join(".git").exists());
        let root_keys = candidate_path_keys(&wt_root).await;

        let mut protected_branch_set: HashSet<String> = protected_branches.iter().filter_map(|b| non_empty_trimmed(strip_heads_prefix(b)).map(ToString::to_string)).collect();
        if is_git && let Ok(porcelain) = list_git_worktrees_porcelain(&clean_root).await {
            for wt in porcelain {
                if relative_under_worktrees_root(&wt.path, &root_keys).await.is_none() && let Some(b) = wt.branch { protected_branch_set.insert(b); }
            }
        }

        let mut protected_path_keys = HashSet::new();
        for p in protected_paths { insert_path_keys(&mut protected_path_keys, p).await; }
        if let Ok(cwd) = std::env::current_dir() && let Some(rel) = relative_under_worktrees_root(&cwd, &root_keys).await {
            let mut comps = rel.split('/').filter(|s| !s.is_empty());
            if let (Some(rs), Some(ts)) = (comps.next(), comps.next()) { insert_path_keys(&mut protected_path_keys, &wt_root.join(rs).join(ts)).await; }
        }

        let entries = self.list_lokiro_worktrees(&clean_root).await?;
        let preexisting_run_dirs = list_immediate_subdirs(&wt_root).await;
        let (mut report, mut removed_path_keys) = (PruneWorktreesReport { dry_run, ..PruneWorktreesReport::default() }, HashSet::new());

        for entry in entries {
            if is_entry_protected(&entry, &wt_root, &protected_branch_set, &protected_path_keys).await {
                report.skipped_protected.push(entry);
                continue;
            }
            if dry_run {
                if let Some(ref p) = entry.worktree_path { report.removed_worktrees.push(p.clone()); insert_path_keys(&mut removed_path_keys, p).await; }
                if entry.branch_exists && let Some(ref b) = entry.branch { report.removed_branches.push(b.clone()); }
            } else if let Some(ref wt_path) = entry.worktree_path {
                let branch_to_delete = entry.branch_exists.then_some(entry.branch.as_deref()).flatten();
                if is_git {
                    match self.cleanup_worktree(&clean_root, wt_path, branch_to_delete).await {
                        Ok(()) => { report.removed_worktrees.push(wt_path.clone()); if let Some(b) = branch_to_delete { report.removed_branches.push(b.to_string()); } }
                        Err(e) => report.errors.push(format!("failed to remove worktree {}: {e}", wt_path.display())),
                    }
                } else {
                    match tokio::fs::remove_dir_all(wt_path).await {
                        Err(e) if wt_path.exists() => report.errors.push(format!("failed to remove directory {}: {e}", wt_path.display())),
                        _ => { report.removed_worktrees.push(wt_path.clone()); try_remove_empty_run_parent(&clean_root, wt_path).await; }
                    }
                }
            } else if is_git && entry.branch_exists && let Some(ref branch) = entry.branch {
                match run_git_checked(&clean_root, &["branch", "-D", branch]).await {
                    Ok(_) => report.removed_branches.push(branch.clone()),
                    Err(e) => report.errors.push(format!("failed to delete branch {branch}: {e}")),
                }
            }
        }

        for run_dir in preexisting_run_dirs {
            if is_path_protected(&run_dir, &protected_path_keys).await { continue; }
            let remove = if dry_run { will_dir_be_empty_after_removals(&run_dir, &removed_path_keys).await } else { !run_dir.exists() || tokio::fs::remove_dir(&run_dir).await.is_ok() };
            if remove { report.removed_empty_run_dirs.push(run_dir); }
        }
        if !dry_run && is_git {
            match run_git_checked(&clean_root, &["worktree", "prune"]).await {
                Ok(_) => report.git_pruned = true,
                Err(e) => report.errors.push(format!("git worktree prune failed: {e}")),
            }
        }
        Ok(report)
    }
}

pub use lokiro_core::short_id;

struct PorcelainWorktree { path: PathBuf, head_sha: Option<String>, branch: Option<String>, prunable: bool, locked: bool }

fn worktrees_root(clean_root: &Path) -> PathBuf { clean_root.join(".lokiro").join("worktrees") }
fn merge_worktrees_root(clean_root: &Path) -> PathBuf { clean_root.join(".lokiro").join("merge_worktrees") }
fn is_lokiro_internal_path(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    norm == ".lokiro" || norm.starts_with(".lokiro/")
}
fn paths_eq_platform(a: &str, b: &str) -> bool {
    let (na, nb) = (a.replace('\\', "/"), b.replace('\\', "/"));
    if cfg!(windows) { na.eq_ignore_ascii_case(&nb) } else { na == nb }
}
fn combine_git_output(out: &Output) -> String {
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    [stdout.trim(), stderr.trim()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
}
fn is_local_working_tree_merge_blocker(raw_output: &str) -> bool {
    let lower = raw_output.to_ascii_lowercase();
    [
        "would be overwritten by merge",
        "would be overwritten by checkout",
        "commit your changes or stash them",
        "untracked working tree files would be overwritten",
        "local changes to the following files",
    ].iter().any(|needle| lower.contains(needle))
}
fn parse_overwritten_paths_from_git_output(raw_output: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut in_list = false;
    for line in raw_output.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("would be overwritten by merge") || lower.contains("would be overwritten by checkout") {
            in_list = true;
            continue;
        }
        if !in_list { continue; }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Please ") || trimmed == "Aborting" || (!line.starts_with('\t') && !line.starts_with("  ")) {
            in_list = false;
            continue;
        }
        let norm = unquote_git_path(trimmed).replace('\\', "/");
        if !norm.is_empty() && !is_lokiro_internal_path(&norm) {
            push_unique(&mut paths, norm);
        }
    }
    paths
}
fn compute_colliding_paths(merged_files: &[String], dirty_paths: &[String], raw_output: &str) -> Vec<String> {
    let mut out = Vec::new();
    for mf in merged_files {
        let norm = mf.replace('\\', "/");
        if is_lokiro_internal_path(&norm) { continue; }
        if dirty_paths.iter().any(|dp| paths_eq_platform(dp, &norm)) {
            push_unique(&mut out, norm);
        }
    }
    for op in parse_overwritten_paths_from_git_output(raw_output) {
        if !out.iter().any(|existing| paths_eq_platform(existing, &op)) {
            out.push(op);
        }
    }
    out.sort();
    out
}
async fn create_detached_merge_worktree(clean_root: &Path, target_sha: &str, prefix: &str) -> LokiroResult<PathBuf> {
    let root = merge_worktrees_root(clean_root);
    tokio::fs::create_dir_all(&root).await
        .map_err(|e| LokiroError::Runtime(format!("failed to create merge worktree root {}: {e}", root.display())))?;
    let slot_name = format!("{prefix}-{}", short_id(&uuid::Uuid::new_v4().simple().to_string()));
    let wt_path = root.join(slot_name);
    let wt_str = path_for_git(&wt_path)?;
    if wt_path.exists() {
        let _ = remove_dir_all_with_retry(&wt_path).await;
        let _ = run_git_raw(clean_root, &["worktree", "prune"]).await;
    }
    let args = ["worktree", "add", "--detach", wt_str.as_str(), target_sha];
    if let Err(first_err) = run_git_checked(clean_root, &args).await {
        let _ = run_git_raw(clean_root, &["worktree", "prune"]).await;
        if run_git_checked(clean_root, &args).await.is_err() {
            return Err(first_err);
        }
    }
    Ok(wt_path)
}

#[allow(clippy::too_many_arguments)]
async fn build_branch_conflict_details(
    cwd: &Path, branch: &str, target_branch: &str, merge_base_sha: Option<String>,
    target_head_sha: Option<String>, branch_head_sha: Option<String>, unmerged_paths: Vec<String>, raw_output: String,
) -> MergeConflictDetails {
    let mut commits_by_path = list_target_commits_for_paths(cwd, merge_base_sha.as_deref(), target_head_sha.as_deref(), &unmerged_paths).await;
    let mut conflicted_files = Vec::with_capacity(unmerged_paths.len());
    for path in unmerged_paths {
        let conflict_excerpt = read_conflict_excerpt(&cwd.join(&path)).await;
        let target_commits = commits_by_path.remove(&path).unwrap_or_default();
        conflicted_files.push(ConflictedFileInfo { path, target_commits, conflict_excerpt });
    }
    MergeConflictDetails {
        branch: branch.to_string(),
        target_branch: target_branch.to_string(),
        merge_base_sha,
        target_head_sha,
        branch_head_sha,
        conflicted_files,
        raw_output,
        conflict_kind: MergeConflictKind::BranchConflict,
        local_diff_excerpt: None,
    }
}
async fn read_optional_file_bytes(path: &Path) -> Option<Vec<u8>> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    if !meta.is_file() { return None; }
    tokio::fs::read(path).await.ok()
}
async fn hash_file_snapshot(path: &Path) -> Option<String> {
    read_optional_file_bytes(path).await.map(|b| lokiro_core::sha256_hex(&b))
}
async fn git_show_blob(cwd: &Path, rev: &str, rel_path: &str) -> Option<Vec<u8>> {
    let spec = format!("{rev}:{}", rel_path.replace('\\', "/"));
    let out = run_git_raw(cwd, &["show", &spec]).await.ok()?;
    out.status.success().then_some(out.stdout)
}
fn is_binary_bytes(bytes: &[u8]) -> bool { bytes.iter().take(8192).any(|&b| b == 0) }
fn synthesize_text_conflict(ours_label: &str, ours_body: &str, theirs_label: &str, theirs_body: &str) -> Vec<u8> {
    let mut out = format!("<<<<<<< {ours_label}\n{ours_body}");
    if !ours_body.is_empty() && !ours_body.ends_with('\n') { out.push('\n'); }
    out.push_str("=======\n");
    out.push_str(theirs_body);
    if !theirs_body.is_empty() && !theirs_body.ends_with('\n') { out.push('\n'); }
    out.push_str(&format!(">>>>>>> {theirs_label}\n"));
    out.into_bytes()
}
async fn three_way_merge_local_file(
    _rel_path: &str, branch: &str, base: Option<&[u8]>, local: Option<&[u8]>, theirs: Option<&[u8]>,
) -> LokiroResult<(Option<Vec<u8>>, bool)> {
    if local == theirs { return Ok((theirs.map(|b| b.to_vec()), false)); }
    if local == base { return Ok((theirs.map(|b| b.to_vec()), false)); }
    if theirs == base { return Ok((local.map(|b| b.to_vec()), false)); }

    let theirs_label = format!("branch {branch}");
    match (local, theirs) {
        (None, Some(t)) => {
            if is_binary_bytes(t) { return Ok((Some(t.to_vec()), true)); }
            let body = String::from_utf8_lossy(t);
            Ok((Some(synthesize_text_conflict("local uncommitted changes (FILE DELETED locally)", "", &theirs_label, &body)), true))
        }
        (Some(l), None) => {
            if is_binary_bytes(l) { return Ok((Some(l.to_vec()), true)); }
            let body = String::from_utf8_lossy(l);
            Ok((Some(synthesize_text_conflict("local uncommitted changes", &body, &format!("{theirs_label} (FILE DELETED by branch)"), "")), true))
        }
        (None, None) => Ok((None, false)),
        (Some(l), Some(t)) => {
            let b = base.unwrap_or(&[]);
            if is_binary_bytes(l) || is_binary_bytes(t) || is_binary_bytes(b) {
                return Ok((Some(l.to_vec()), true));
            }
            let mf_dir = std::env::temp_dir().join(format!("lokiro-mf-{}", uuid::Uuid::new_v4().simple()));
            tokio::fs::create_dir_all(&mf_dir).await
                .map_err(|e| LokiroError::Runtime(format!("failed to create temp merge-file dir {}: {e}", mf_dir.display())))?;
            let (ours_p, base_p, theirs_p) = (mf_dir.join("ours"), mf_dir.join("base"), mf_dir.join("theirs"));
            let res = async {
                tokio::fs::write(&ours_p, l).await.map_err(|e| LokiroError::Runtime(format!("failed to write merge-file ours: {e}")))?;
                tokio::fs::write(&base_p, b).await.map_err(|e| LokiroError::Runtime(format!("failed to write merge-file base: {e}")))?;
                tokio::fs::write(&theirs_p, t).await.map_err(|e| LokiroError::Runtime(format!("failed to write merge-file theirs: {e}")))?;
                let (ours_s, base_s, theirs_s) = (path_for_git(&ours_p)?, path_for_git(&base_p)?, path_for_git(&theirs_p)?);
                let out = run_git_raw(&mf_dir, &[
                    "merge-file", "-p", "-q",
                    "-L", "local uncommitted changes",
                    "-L", "base (HEAD)",
                    "-L", &theirs_label,
                    &ours_s, &base_s, &theirs_s,
                ]).await;
                match out {
                    Ok(o) => match o.status.code() {
                        Some(0) => Ok((Some(o.stdout), false)),
                        Some(c) if (1..128).contains(&c) => Ok((Some(o.stdout), true)),
                        _ => Ok((Some(synthesize_text_conflict("local uncommitted changes", &String::from_utf8_lossy(l), &theirs_label, &String::from_utf8_lossy(t))), true)),
                    },
                    Err(_) => Ok((Some(synthesize_text_conflict("local uncommitted changes", &String::from_utf8_lossy(l), &theirs_label, &String::from_utf8_lossy(t))), true)),
                }
            }.await;
            let _ = tokio::fs::remove_dir_all(&mf_dir).await;
            res
        }
    }
}
async fn capture_local_diff_excerpt(clean_root: &Path, paths: &[String], max_bytes: usize) -> String {
    if paths.is_empty() { return String::new(); }
    let mut args = with_uncached_prefix(&["diff", "HEAD", "--"]);
    args.extend(paths.iter().map(String::as_str));
    let mut excerpt = match run_git_bounded(clean_root, &args, max_bytes).await {
        Ok((text, cut)) => truncate_utf8_with_marker_forced(&text, max_bytes, cut).0,
        Err(_) => String::new(),
    };
    let untracked = run_git_lines(clean_root, &["ls-files", "--others", "--exclude-standard"], true).await;
    for rel in paths {
        if untracked.iter().any(|u| paths_eq_platform(u, rel)) && excerpt.len() < max_bytes {
            if !excerpt.is_empty() && !excerpt.ends_with('\n') { excerpt.push('\n'); }
            let header = format!("diff --git a/{rel} b/{rel}\n(local untracked file)\n");
            let remaining = max_bytes.saturating_sub(excerpt.len());
            if header.len() <= remaining {
                excerpt.push_str(&header);
            } else {
                break;
            }
        }
    }
    excerpt
}
async fn run_git_with_stdin(cwd: &Path, args: &[&str], stdin_bytes: Vec<u8>) -> LokiroResult<Output> {
    let (cwd_owned, args_owned) = (cwd.to_path_buf(), args.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
    let args_desc = args_owned.join(" ");
    let git_bin = resolve_git_binary();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut child = std::process::Command::new(git_bin)
            .args(&args_owned)
            .current_dir(&cwd_owned)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&stdin_bytes)?;
            drop(stdin);
        }
        child.wait_with_output()
    })
    .await
    .map_err(|e| LokiroError::Runtime(format!("git task join failed for {args_desc}: {e}")))?
    .map_err(|e| LokiroError::Runtime(format!("failed to execute git {args_desc}: {e}")))
}
async fn apply_merge_commit_with_reconciled_local_files(
    clean_root: &Path, target_branch: &str, merge_commit_sha: &str,
    colliding_paths: &[String], reconciled: &HashMap<String, Option<Vec<u8>>>,
) -> LokiroResult<()> {
    if current_branch(clean_root).await.as_deref() != Some(target_branch) {
        return Err(LokiroError::Runtime(format!("expected repo {} to be on branch '{target_branch}' before applying merge", clean_root.display())));
    }
    let safe_paths: Vec<String> = colliding_paths.iter().filter(|p| !is_lokiro_internal_path(p)).cloned().collect();
    let stash_before = run_git_opt_stdout(clean_root, &["rev-parse", "--verify", "--quiet", "refs/stash"]).await;
    if !safe_paths.is_empty() {
        let stdin_buf = safe_paths.join("\0").into_bytes();
        let stash_out = run_git_with_stdin(
            clean_root,
            &["stash", "push", "--include-untracked", "-m", "lokiro: temporary merge backup", "--pathspec-from-file=-", "--pathspec-file-nul"],
            stdin_buf,
        ).await?;
        if !stash_out.status.success() {
            return Err(format_git_failure(&["stash", "push"], stash_out.status.code(), &stash_out.stdout, &stash_out.stderr));
        }
    }
    let stash_after = run_git_opt_stdout(clean_root, &["rev-parse", "--verify", "--quiet", "refs/stash"]).await;
    let created_stash = stash_after.is_some() && stash_after != stash_before;

    let ff_res = run_git_raw(clean_root, &["merge", "--ff-only", merge_commit_sha]).await?;
    if !ff_res.status.success() {
        if created_stash {
            let _ = run_git_raw(clean_root, &["stash", "pop", "--quiet"]).await;
        }
        return Err(format_git_failure(&["merge", "--ff-only", merge_commit_sha], ff_res.status.code(), &ff_res.stdout, &ff_res.stderr));
    }

    for rel in &safe_paths {
        if let Some(content_opt) = reconciled.get(rel) {
            let dst = clean_root.join(rel);
            match content_opt {
                Some(bytes) => {
                    if let Some(parent) = dst.parent() {
                        tokio::fs::create_dir_all(parent).await
                            .map_err(|e| LokiroError::Runtime(format!("failed to create directory {}: {e}", parent.display())))?;
                    }
                    tokio::fs::write(&dst, bytes).await
                        .map_err(|e| LokiroError::Runtime(format!("failed to write reconciled file {}: {e}", dst.display())))?;
                }
                None => {
                    if dst.exists() {
                        tokio::fs::remove_file(&dst).await
                            .map_err(|e| LokiroError::Runtime(format!("failed to remove reconciled deleted file {}: {e}", dst.display())))?;
                    }
                }
            }
        }
    }

    if created_stash && run_git_opt_stdout(clean_root, &["rev-parse", "--verify", "--quiet", "refs/stash"]).await == stash_after {
        let _ = run_git_raw(clean_root, &["stash", "drop", "--quiet", "stash@{0}"]).await;
    }
    Ok(())
}
fn worktree_slot(clean_root: &Path, run_id: &str, task_id: &str) -> (PathBuf, String) {
    let (rs, ts) = (short_id(run_id), short_id(task_id));
    (worktrees_root(clean_root).join(&rs).join(&ts), format!("lokiro/{rs}/{ts}"))
}
fn resolve_base_ref(base_ref: Option<&str>) -> String { base_ref.and_then(non_empty_trimmed).unwrap_or("HEAD").to_string() }
fn strip_heads_prefix(raw: &str) -> &str { let t = raw.trim(); t.strip_prefix("refs/heads/").unwrap_or(t) }
fn is_git_worktree(path: &Path) -> bool { path.exists() && path.join(".git").exists() }
fn push_unique(vec: &mut Vec<String>, item: String) { if !item.is_empty() && !vec.contains(&item) { vec.push(item); } }
fn is_git_commit_sha(line: &str) -> bool { (line.len() == 40 || line.len() == 64) && line.bytes().all(|b| b.is_ascii_hexdigit()) }
fn unquote_git_path(raw: &str) -> String { let t = raw.trim(); t.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(t).to_string() }
fn parse_git_path_lines(bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for p in String::from_utf8_lossy(bytes).lines().map(unquote_git_path) { push_unique(&mut out, p); }
    out
}
fn resolve_rel_path(base: &Path, raw: &str) -> PathBuf { let p = PathBuf::from(raw); if p.is_absolute() { p } else { base.join(p) } }
fn insert_indexed_entry(entries: &mut Vec<ManagedWorktreeEntry>, idx_by_key: &mut HashMap<String, usize>, keys: Vec<String>, entry: ManagedWorktreeEntry) {
    let idx = entries.len();
    entries.push(entry);
    for k in keys { idx_by_key.insert(k, idx); }
}

fn normalize_path_key(path: &Path) -> String {
    let mut s = strip_windows_verbatim_prefix(path).to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') && !(s.len() == 3 && s.as_bytes()[1] == b':') { s.pop(); }
    #[cfg(windows)] { s = s.to_lowercase(); }
    s
}

async fn candidate_path_keys(path: &Path) -> Vec<String> {
    let mut keys = Vec::with_capacity(2);
    push_unique(&mut keys, normalize_path_key(path));
    if let Ok(canon) = tokio::fs::canonicalize(path).await { push_unique(&mut keys, normalize_path_key(&canon)); }
    keys
}
async fn insert_path_keys(set: &mut HashSet<String>, path: &Path) { for k in candidate_path_keys(path).await { set.insert(k); } }
async fn paths_refer_to_same_location(a: &Path, b: &Path) -> bool {
    let (ak, bk) = tokio::join!(candidate_path_keys(a), candidate_path_keys(b));
    ak.iter().any(|k| bk.contains(k))
}
async fn try_remove_empty_run_parent(clean_root: &Path, clean_wt: &Path) {
    if let Some(parent) = clean_wt.parent() && let Some(gp) = parent.parent() && paths_refer_to_same_location(gp, &worktrees_root(clean_root)).await {
        let _ = tokio::fs::remove_dir(parent).await;
    }
}

async fn relative_under_worktrees_root(path: &Path, root_keys: &[String]) -> Option<String> {
    for key in candidate_path_keys(path).await {
        for rk in root_keys {
            if let Some(rel) = key.strip_prefix(rk.as_str()).and_then(|r| r.strip_prefix('/')).filter(|r| !r.is_empty()) {
                let orig_norm = strip_windows_verbatim_prefix(path).to_string_lossy().replace('\\', "/");
                let orig = orig_norm.trim_end_matches('/');
                if orig.len() >= rel.len() && orig.is_char_boundary(orig.len() - rel.len()) {
                    let tail = &orig[orig.len() - rel.len()..];
                    let same = if cfg!(windows) { tail.to_lowercase() == rel } else { tail == rel };
                    if same && !tail.is_empty() { return Some(tail.to_string()); }
                }
                return Some(rel.to_string());
            }
        }
    }
    None
}

fn parse_rel_worktree_ids(rel: &str) -> (Option<String>, Option<String>) {
    let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        [rs, ts] => (Some((*rs).to_string()), Some((*ts).to_string())),
        [rs] => (Some((*rs).to_string()), None),
        _ => (None, None),
    }
}
fn parse_lokiro_branch_ids(branch: &str) -> (Option<String>, Option<String>) { branch.strip_prefix("lokiro/").map_or((None, None), parse_rel_worktree_ids) }

async fn run_git_stdout_retry_nonempty(cwd: &Path, args: &[&str]) -> LokiroResult<Option<String>> {
    for attempt in 0..4 {
        let out = run_git_raw(cwd, args).await?;
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if !text.trim().is_empty() { return Ok(Some(text.into_owned())); }
        }
        if attempt < 3 { tokio::time::sleep(Duration::from_millis(25)).await; }
    }
    Ok(None)
}

async fn list_git_worktrees_porcelain(clean_root: &Path) -> LokiroResult<Vec<PorcelainWorktree>> {
    let Some(text) = run_git_stdout_retry_nonempty(clean_root, &["worktree", "list", "--porcelain"]).await? else { return Ok(Vec::new()); };
    let (mut results, mut current) = (Vec::new(), None::<PorcelainWorktree>);
    for line in text.lines().map(|l| l.trim_end_matches('\r')) {
        if line.is_empty() {
            if let Some(wt) = current.take() { results.push(wt); }
        } else if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(wt) = current.take() { results.push(wt); }
            current = Some(PorcelainWorktree { path: strip_windows_verbatim_prefix(Path::new(p.trim())), head_sha: None, branch: None, prunable: false, locked: false });
        } else if let Some(wt) = current.as_mut() {
            if let Some(sha) = line.strip_prefix("HEAD ").and_then(non_empty_trimmed) { wt.head_sha = Some(sha.to_string()); }
            else if let Some(bref) = line.strip_prefix("branch ") && let Some(b) = non_empty_trimmed(strip_heads_prefix(bref)) { wt.branch = Some(b.to_string()); }
            else if line == "prunable" || line.starts_with("prunable ") { wt.prunable = true; }
            else if line == "locked" || line.starts_with("locked ") { wt.locked = true; }
        }
    }
    if let Some(wt) = current { results.push(wt); }
    Ok(results)
}

async fn list_lokiro_branches(clean_root: &Path) -> LokiroResult<Vec<(String, String)>> {
    let Some(text) = run_git_stdout_retry_nonempty(clean_root, &["for-each-ref", "--format=%(refname:short)%09%(objectname)", "refs/heads"]).await? else { return Ok(Vec::new()); };
    Ok(text.lines().filter_map(non_empty_trimmed).filter_map(|line| {
        let (name, sha) = line.split_once('\t').map_or((line, ""), |(n, s)| (n.trim(), s.trim()));
        name.starts_with("lokiro/").then(|| (name.to_string(), sha.to_string()))
    }).collect())
}

async fn list_subdirs_checked(dir: &Path) -> LokiroResult<Vec<PathBuf>> {
    if !dir.is_dir() { return Ok(Vec::new()); }
    let mut entries = tokio::fs::read_dir(dir).await.map_err(|e| LokiroError::Runtime(format!("failed to read {}: {e}", dir.display())))?;
    let mut out = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(|e| LokiroError::Runtime(format!("failed to iterate {}: {e}", dir.display())))? {
        if entry.file_type().await.is_ok_and(|ft| ft.is_dir()) { out.push(strip_windows_verbatim_prefix(&entry.path())); }
    }
    out.sort();
    Ok(out)
}
async fn list_immediate_subdirs(dir: &Path) -> Vec<PathBuf> { list_subdirs_checked(dir).await.unwrap_or_default() }
async fn is_dir_empty(dir: &Path) -> bool {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else { return false; };
    matches!(entries.next_entry().await, Ok(None))
}

async fn is_path_protected(path: &Path, protected_keys: &HashSet<String>) -> bool {
    !protected_keys.is_empty() && candidate_path_keys(path).await.iter().any(|key| {
        protected_keys.contains(key) || protected_keys.iter().any(|pk| key.starts_with(pk.as_str()) && key.as_bytes().get(pk.len()) == Some(&b'/'))
    })
}
async fn is_entry_protected(entry: &ManagedWorktreeEntry, wt_root: &Path, protected_branches: &HashSet<String>, protected_keys: &HashSet<String>) -> bool {
    if entry.branch.as_ref().is_some_and(|b| protected_branches.contains(b)) { return true; }
    let mut paths = Vec::with_capacity(3);
    if let Some(ref p) = entry.worktree_path { paths.push(p.clone()); }
    if let Some(ref rs) = entry.run_short {
        let run_dir = wt_root.join(rs);
        if let Some(ref ts) = entry.task_short { paths.push(run_dir.join(ts)); }
        paths.push(run_dir);
    }
    for p in &paths { if is_path_protected(p, protected_keys).await { return true; } }
    false
}
async fn will_dir_be_empty_after_removals(run_dir: &Path, removed_keys: &HashSet<String>) -> bool {
    let Ok(mut entries) = tokio::fs::read_dir(run_dir).await else { return false; };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if !candidate_path_keys(&entry.path()).await.iter().any(|k| removed_keys.contains(k)) { return false; }
    }
    true
}
async fn remove_dir_all_with_retry(path: &Path) -> LokiroResult<()> {
    for attempt in 0..5 {
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => return Ok(()),
            Err(_) if !path.exists() => return Ok(()),
            Err(err) if attempt == 4 => return Err(LokiroError::Runtime(format!("failed to remove worktree directory {}: {err}", path.display()))),
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    Ok(())
}
fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(stripped) = path.to_string_lossy().strip_prefix(r"\\?\") { return PathBuf::from(stripped); }
    path.to_path_buf()
}
fn path_for_git(path: &Path) -> LokiroResult<String> {
    strip_windows_verbatim_prefix(path).to_str().map(|s| s.replace('\\', "/")).ok_or_else(|| LokiroError::Runtime(format!("non-UTF-8 path: {}", path.display())))
}

async fn stage_and_commit_worktree(
    worktree_path: &Path, message: &str, default_msg: &str,
    fallback_user_name: &str, fallback_user_email: &str, skip_if_unmerged: bool,
) -> LokiroResult<Option<String>> {
    let clean_wt = strip_windows_verbatim_prefix(worktree_path);
    if !is_git_worktree(&clean_wt) || (skip_if_unmerged && !list_unmerged_paths(&clean_wt).await.is_empty()) { return Ok(None); }
    run_git_checked_uncached(&clean_wt, &["add", "-A"]).await?;
    let staged = run_git_raw(&clean_wt, &["diff", "--cached", "--quiet"]).await?;
    match staged.status.code() {
        Some(0) => return Ok(None),
        Some(1) => {}
        other => return Err(format_git_failure(&["diff", "--cached", "--quiet"], other, &staged.stdout, &staged.stderr)),
    }

    let commit_msg = non_empty_trimmed(message).unwrap_or(default_msg);
    let (has_name, has_email) = check_git_user_identity(&clean_wt).await;
    let (name_cfg, email_cfg) = (format!("user.name={fallback_user_name}"), format!("user.email={fallback_user_email}"));
    let mut args = Vec::new();
    if !has_name { args.extend(["-c", name_cfg.as_str()]); }
    if !has_email { args.extend(["-c", email_cfg.as_str()]); }
    args.extend(["commit", "--no-verify", "-m", commit_msg]);
    run_git_checked(&clean_wt, &args).await?;
    Ok(Some(head_sha_required(&clean_wt).await?))
}

async fn check_git_user_identity(cwd: &Path) -> (bool, bool) {
    let Ok(out) = run_git_raw(cwd, &["config", "--get-regexp", r"^user\.(name|email)$"]).await else { return (false, false); };
    if !out.status.success() { return (false, false); }
    let (mut has_name, mut has_email) = (false, false);
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((key, val)) = line.trim().split_once(char::is_whitespace) && !val.trim().is_empty() {
            has_name |= key.eq_ignore_ascii_case("user.name");
            has_email |= key.eq_ignore_ascii_case("user.email");
        }
    }
    (has_name, has_email)
}

pub fn resolve_git_binary() -> &'static Path {
    static GIT_BIN: OnceLock<PathBuf> = OnceLock::new();
    GIT_BIN.get_or_init(|| {
        #[cfg(windows)]
        if let Some(path_var) = std::env::var_os("PATH") {
            return resolve_git_binary_from_path_with(&path_var, git_binary_is_runnable);
        }
        PathBuf::from("git")
    })
}

#[cfg(windows)]
fn git_binary_is_runnable(path: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    path.is_file()
        && std::process::Command::new(path)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success())
}

#[cfg(any(windows, test))]
fn resolve_git_binary_from_path_with<F: FnMut(&Path) -> bool>(
    path_var: &std::ffi::OsStr,
    mut is_runnable: F,
) -> PathBuf {
    let mut first_existing: Option<PathBuf> = None;
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join("git.exe");
        if !candidate.is_file() { continue; }
        if first_existing.is_none() { first_existing = Some(candidate.clone()); }
        // Prefer direct Git for Windows toolchain binaries over the `cmd/git.exe` wrapper,
        // checking newer toolchains (`ucrt64`, `clangarm64`) as well as legacy ones and
        // verifying the binary actually runs (upgraded installs can leave broken stubs behind).
        if dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("cmd"))
            && let Some(git_root) = dir.parent()
        {
            for flavor in ["ucrt64", "clangarm64", "mingw64", "mingw32"] {
                let direct_git = git_root.join(flavor).join("bin").join("git.exe");
                if direct_git.is_file() && is_runnable(&direct_git) { return direct_git; }
            }
        }
        if is_runnable(&candidate) { return candidate; }
    }
    first_existing.unwrap_or_else(|| PathBuf::from("git"))
}

fn with_uncached_prefix<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut full = Vec::with_capacity(args.len() + UNCACHED_GIT_PREFIX.len());
    full.extend_from_slice(&UNCACHED_GIT_PREFIX);
    full.extend_from_slice(args);
    full
}

fn format_git_failure(args: &[&str], status: Option<i32>, stdout: &[u8], stderr: &[u8]) -> LokiroError {
    LokiroError::Runtime(format!(
        "git {} failed (status {:?}): {} {}",
        args.join(" "), status, String::from_utf8_lossy(stdout).trim(), String::from_utf8_lossy(stderr).trim()
    ))
}

async fn run_git_raw(cwd: &Path, args: &[&str]) -> LokiroResult<Output> {
    let (cwd_owned, args_owned) = (cwd.to_path_buf(), args.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
    let args_desc = args_owned.join(" ");
    let git_bin = resolve_git_binary();
    tokio::task::spawn_blocking(move || std::process::Command::new(git_bin).args(&args_owned).current_dir(&cwd_owned).output())
        .await
        .map_err(|e| LokiroError::Runtime(format!("git task join failed for {args_desc}: {e}")))?
        .map_err(|e| LokiroError::Runtime(format!("failed to execute git {args_desc}: {e}")))
}
async fn run_git_raw_uncached(cwd: &Path, args: &[&str]) -> LokiroResult<Output> { run_git_raw(cwd, &with_uncached_prefix(args)).await }
async fn run_git_checked(cwd: &Path, args: &[&str]) -> LokiroResult<Output> {
    let out = run_git_raw(cwd, args).await?;
    if !out.status.success() { return Err(format_git_failure(args, out.status.code(), &out.stdout, &out.stderr)); }
    Ok(out)
}
async fn run_git_checked_uncached(cwd: &Path, args: &[&str]) -> LokiroResult<Output> { run_git_checked(cwd, &with_uncached_prefix(args)).await }

async fn run_git_stdout(cwd: &Path, args: &[&str]) -> LokiroResult<String> {
    for _ in 0..4 {
        let out = run_git_checked(cwd, args).await?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !text.is_empty() { return Ok(text); }
    }
    Err(LokiroError::Runtime(format!("git {} returned empty stdout after retries", args.join(" "))))
}
async fn run_git_opt_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = run_git_raw(cwd, args).await.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}
async fn run_git_ok(cwd: &Path, args: &[&str]) -> bool { run_git_raw(cwd, args).await.is_ok_and(|out| out.status.success()) }
async fn run_git_lines(cwd: &Path, args: &[&str], uncached: bool) -> Vec<String> {
    let res = if uncached { run_git_raw_uncached(cwd, args).await } else { run_git_raw(cwd, args).await };
    match res { Ok(out) if out.status.success() => parse_git_path_lines(&out.stdout), _ => Vec::new() }
}

fn parse_porcelain_stdout(bytes: &[u8]) -> (Vec<(bool, String)>, bool) {
    let (mut entries, mut saw_any) = (Vec::new(), false);
    for line in String::from_utf8_lossy(bytes).lines() {
        if line.len() < 4 { continue; }
        saw_any = true;
        let raw = line[3..].trim();
        let path = unquote_git_path(raw.rsplit_once(" -> ").map_or(raw, |(_, dst)| dst));
        if !path.is_empty() { entries.push((&line[..2] == "??", path)); }
    }
    (entries, saw_any)
}

async fn scan_working_tree(cwd: &Path, tracked_args: Option<&[&str]>, require_status: bool) -> LokiroResult<(Vec<String>, Vec<String>, bool)> {
    let status_args = &["status", "--porcelain", "-uall"];
    let status_fut = async {
        if require_status { run_git_checked_uncached(cwd, status_args).await.map(|o| Some(o.stdout)) }
        else { Ok(run_git_raw_uncached(cwd, status_args).await.ok().filter(|o| o.status.success()).map(|o| o.stdout)) }
    };
    let tracked_fut = async { match tracked_args { Some(args) => run_git_lines(cwd, args, true).await, None => Vec::new() } };
    let (status_res, tracked, other) = tokio::join!(status_fut, tracked_fut, run_git_lines(cwd, &["ls-files", "--others", "--exclude-standard"], true));
    let (mut changed, mut untracked, mut has_uncommitted) = (Vec::new(), Vec::new(), false);
    if let Some(bytes) = status_res? {
        let (entries, saw_any) = parse_porcelain_stdout(&bytes);
        has_uncommitted |= saw_any;
        for (is_untracked, p) in entries {
            push_unique(&mut changed, p.clone());
            if is_untracked { push_unique(&mut untracked, p); }
        }
    }
    for p in tracked { push_unique(&mut changed, p); }
    for p in other { has_uncommitted = true; push_unique(&mut changed, p.clone()); push_unique(&mut untracked, p); }
    Ok((changed, untracked, has_uncommitted))
}

fn append_untracked_stat(stat: &mut String, untracked: &[String], dedup: bool) {
    if untracked.is_empty() { return; }
    if !stat.is_empty() { stat.push('\n'); }
    for uf in untracked { if !dedup || !stat.contains(uf) { stat.push_str(&format!(" {uf} | (new untracked file)\n")); } }
    let len = stat.trim_end().len();
    stat.truncate(len);
}

async fn list_unmerged_paths(cwd: &Path) -> Vec<String> { run_git_lines(cwd, &["diff", "--name-only", "--diff-filter=U"], true).await }

async fn list_merged_files(cwd: &Path, target_head_sha: Option<&str>, merge_sha: &str) -> Vec<String> {
    let range = target_head_sha.map(|b| format!("{b}..{merge_sha}"));
    let args: Vec<&str> = match range.as_deref() {
        Some(r) => vec!["-c", "core.quotepath=false", "diff", "--name-only", r],
        None => vec!["-c", "core.quotepath=false", "diff-tree", "--no-commit-id", "--name-only", "-r", "-m", "--first-parent", merge_sha],
    };
    for attempt in 0..3 {
        let Ok(out) = run_git_raw(cwd, &args).await else { return Vec::new(); };
        if !out.status.success() { return Vec::new(); }
        let files = parse_git_path_lines(&out.stdout);
        if !files.is_empty() || target_head_sha == Some(merge_sha) || attempt == 2 { return files; }
    }
    Vec::new()
}

async fn list_worktree_changed_vs_target_paths(cwd: &Path, target_branch: &str) -> Vec<String> {
    let mut paths = run_git_lines(cwd, &["diff", "--name-only", &format!("{target_branch}..HEAD")], true).await;
    if let Ok(out) = run_git_raw_uncached(cwd, &["status", "--porcelain"]).await && out.status.success() {
        for (_, p) in parse_porcelain_stdout(&out.stdout).0 { push_unique(&mut paths, p); }
    }
    paths
}

async fn run_git_bounded(cwd: &Path, args: &[&str], max_bytes: usize) -> LokiroResult<(String, bool)> {
    let args_desc = args.join(" ");
    let mut child = tokio::process::Command::new(resolve_git_binary())
        .args(args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true)
        .spawn().map_err(|e| LokiroError::Runtime(format!("failed to execute git {args_desc}: {e}")))?;
    let mut stdout = child.stdout.take().ok_or_else(|| LokiroError::Runtime(format!("failed to capture git stdout for {args_desc}")))?;
    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let (mut captured, mut chunk) = (Vec::new(), [0u8; 1024]);
        if let Some(mut err_pipe) = stderr {
            while let Ok(n) = err_pipe.read(&mut chunk).await {
                if n == 0 { break; }
                let room = MAX_BOUNDED_STDERR_BYTES.saturating_sub(captured.len());
                if room > 0 { captured.extend_from_slice(&chunk[..n.min(room)]); }
            }
        }
        captured
    });
    let read_cap = max_bytes.saturating_add(4);
    let (mut buf, mut chunk, mut exceeded) = (Vec::with_capacity(read_cap.min(16 * 1024)), [0u8; 4096], false);
    loop {
        let n = stdout.read(&mut chunk).await.map_err(|e| LokiroError::Runtime(format!("failed to read git stdout for {args_desc}: {e}")))?;
        if n == 0 { break; }
        let take = n.min(read_cap.saturating_sub(buf.len()));
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() > max_bytes || n > take { exceeded = true; break; }
    }
    drop(stdout);
    if exceeded {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = stderr_task.await;
        return Ok((decode_potentially_cut_utf8(&buf), true));
    }
    let status = child.wait().await.map_err(|e| LokiroError::Runtime(format!("failed to wait for git {args_desc}: {e}")))?;
    let stderr_bytes = stderr_task.await.unwrap_or_default();
    if !status.success() { return Err(format_git_failure(args, status.code(), &buf, &stderr_bytes)); }
    Ok((String::from_utf8_lossy(&buf).into_owned(), false))
}
fn decode_potentially_cut_utf8(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(valid) => valid.to_string(),
        Err(err) if err.error_len().is_none() => String::from_utf8_lossy(&bytes[..err.valid_up_to()]).into_owned(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

async fn path_exists(path: PathBuf) -> bool { tokio::fs::try_exists(path).await.unwrap_or(false) }
async fn resolve_git_dir(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    let meta = tokio::fs::metadata(&dot_git).await.ok()?;
    if meta.is_dir() { return Some(dot_git); }
    if !meta.is_file() { return None; }
    tokio::fs::read_to_string(&dot_git).await.ok()?.lines().find_map(|l| l.trim().strip_prefix("gitdir:").map(|r| resolve_rel_path(dir, r.trim())))
}
async fn resolve_common_git_dir_from(git_dir: &Path) -> PathBuf {
    tokio::fs::read_to_string(git_dir.join("commondir")).await.ok()
        .and_then(|raw| non_empty_trimmed(&raw).map(|t| resolve_rel_path(git_dir, t)))
        .unwrap_or_else(|| git_dir.to_path_buf())
}
fn push_ref_segments(base: &Path, ref_rel: &str) -> PathBuf {
    ref_rel.split('/').filter(|s| !s.is_empty()).fold(base.to_path_buf(), |mut out, seg| { out.push(seg); out })
}
async fn find_packed_ref(common_dir: &Path, full_ref: &str) -> std::io::Result<Option<String>> {
    Ok(tokio::fs::read_to_string(common_dir.join("packed-refs")).await?.lines().find_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') { return None; }
        let (sha, name) = line.split_once(char::is_whitespace)?;
        (is_git_commit_sha(sha) && name.trim() == full_ref).then(|| sha.to_string())
    }))
}

async fn local_branch_exists(cwd: &Path, branch: &str) -> bool {
    let trimmed = branch.trim();
    let fast = async {
        if trimmed.is_empty() || trimmed.contains("..") || trimmed.starts_with('/') || trimmed.contains('\\') { return None; }
        let common_dir = resolve_common_git_dir_from(&resolve_git_dir(cwd).await?).await;
        if path_exists(common_dir.join("reftable")).await { return None; }
        let full_ref = format!("refs/heads/{trimmed}");
        if path_exists(push_ref_segments(&common_dir, &full_ref)).await { return Some(true); }
        match find_packed_ref(&common_dir, &full_ref).await {
            Ok(sha) => Some(sha.is_some()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => path_exists(common_dir.join("HEAD")).await.then_some(false),
            Err(_) => None,
        }
    }.await;
    match fast {
        Some(exists) => exists,
        None => run_git_ok(cwd, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")]).await,
    }
}

async fn read_git_head(dir: &Path) -> Option<(PathBuf, String)> {
    let git_dir = resolve_git_dir(dir).await?;
    let head = tokio::fs::read_to_string(git_dir.join("HEAD")).await.ok()?.trim().to_string();
    Some((git_dir, head))
}

async fn current_branch(cwd: &Path) -> Option<String> {
    if let Some((_, head)) = read_git_head(cwd).await {
        if let Some(ref_part) = head.strip_prefix("ref:") {
            if let Some(branch) = ref_part.trim().strip_prefix("refs/heads/").filter(|b| !b.is_empty()) { return Some(branch.to_string()); }
        } else if is_git_commit_sha(&head) {
            return None;
        }
    }
    run_git_stdout(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).await.ok().filter(|b| b != "HEAD")
}

async fn head_sha_required(cwd: &Path) -> LokiroResult<String> {
    let fast = async {
        let (git_dir, head) = read_git_head(cwd).await?;
        if is_git_commit_sha(&head) { return Some(head); }
        let ref_name = head.strip_prefix("ref:")?.trim();
        if ref_name.is_empty() { return None; }
        let common_dir = resolve_common_git_dir_from(&git_dir).await;
        if path_exists(common_dir.join("reftable")).await { return None; }
        for base in [&git_dir, &common_dir] {
            if let Ok(raw) = tokio::fs::read_to_string(push_ref_segments(base, ref_name)).await && is_git_commit_sha(raw.trim()) {
                return Some(raw.trim().to_string());
            }
        }
        find_packed_ref(&common_dir, ref_name).await.ok().flatten()
    }.await;
    match fast { Some(sha) => Ok(sha), None => run_git_stdout(cwd, &["rev-parse", "--verify", "HEAD"]).await }
}
async fn head_sha(cwd: &Path) -> Option<String> { head_sha_required(cwd).await.ok() }

async fn has_merge_in_progress(dir: &Path) -> Option<bool> { Some(path_exists(resolve_git_dir(dir).await?.join("MERGE_HEAD")).await) }
async fn is_merge_in_progress(cwd: &Path) -> bool {
    match has_merge_in_progress(cwd).await { Some(v) => v, None => run_git_ok(cwd, &["rev-parse", "--verify", "MERGE_HEAD"]).await }
}
async fn abort_merge_if_in_progress(dir: &Path) {
    if has_merge_in_progress(dir).await != Some(false) { let _ = run_git_raw(dir, &["merge", "--abort"]).await; }
}

async fn file_has_conflict_markers(full_path: &Path) -> bool {
    let Ok(file) = tokio::fs::File::open(full_path).await else { return false; };
    let (mut reader, mut prefix, mut len, mut skip) = (tokio::io::BufReader::new(file), [0u8; 7], 0usize, false);
    while let Ok(buf) = reader.fill_buf().await {
        if buf.is_empty() { break; }
        let consumed = buf.len();
        for &b in buf {
            if b == b'\n' { len = 0; skip = false; continue; }
            if skip { continue; }
            prefix[len] = b;
            len += 1;
            if len == 7 { if matches!(&prefix, b"<<<<<<<" | b"=======" | b">>>>>>>") { return true; } skip = true; }
        }
        reader.consume(consumed);
    }
    false
}

async fn list_target_commits_for_paths(cwd: &Path, merge_base_sha: Option<&str>, target_head_sha: Option<&str>, paths: &[String]) -> HashMap<String, Vec<String>> {
    let mut by_path: HashMap<String, Vec<String>> = HashMap::with_capacity(paths.len());
    if paths.is_empty() { return by_path; }
    let range_str = match (merge_base_sha, target_head_sha) { (Some(b), Some(h)) if b != h => Some(format!("{b}..{h}")), _ => None };
    for chunk in paths.chunks(64) {
        let requested: HashSet<&str> = chunk.iter().map(String::as_str).collect();
        let limit_str = chunk.len().saturating_mul(5).clamp(5, 64).to_string();
        let mut args = vec!["-c", "core.quotepath=false", "log", "--format=%H", "--name-only"];
        if let Some(ref r) = range_str { args.push(r); } else { args.extend(["-n", limit_str.as_str()]); }
        args.push("--");
        args.extend(chunk.iter().map(String::as_str));
        let Ok(out) = run_git_raw(cwd, &args).await else { continue; };
        if !out.status.success() { continue; }
        let mut current_sha: Option<String> = None;
        for line in String::from_utf8_lossy(&out.stdout).lines().filter_map(non_empty_trimmed) {
            if is_git_commit_sha(line) && !requested.contains(line) { current_sha = Some(line.to_string()); continue; }
            if let Some(ref sha) = current_sha {
                let path = unquote_git_path(line);
                if requested.contains(path.as_str()) {
                    let entry = by_path.entry(path).or_default();
                    if (range_str.is_some() || entry.len() < 5) && !entry.contains(sha) { entry.push(sha.clone()); }
                }
            }
        }
    }
    by_path
}

async fn read_bounded_line(reader: &mut tokio::io::BufReader<tokio::fs::File>, max_line_bytes: usize) -> std::io::Result<Option<String>> {
    let (mut raw, mut saw_any) = (Vec::new(), false);
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() { break; }
        saw_any = true;
        let nl = buf.iter().position(|&b| b == b'\n');
        let (part, consume) = nl.map_or((buf, buf.len()), |pos| (&buf[..pos], pos + 1));
        let room = max_line_bytes.saturating_sub(raw.len());
        if room > 0 { raw.extend_from_slice(&part[..part.len().min(room)]); }
        reader.consume(consume);
        if nl.is_some() { break; }
    }
    if !saw_any { return Ok(None); }
    if raw.last() == Some(&b'\r') { raw.pop(); }
    Ok(Some(decode_potentially_cut_utf8(&raw)))
}

fn floor_char_boundary(s: &str, max: usize) -> usize {
    let mut end = max.min(s.len());
    while end > 0 && !s.is_char_boundary(end) { end -= 1; }
    end
}
fn append_excerpt_chunk_bounded(output: &mut String, chunk: &str, max_bytes: usize) -> bool {
    if output.len() + chunk.len() <= max_bytes { output.push_str(chunk); return true; }
    let budget = max_bytes.saturating_sub(TRUNCATION_MARKER.len());
    if output.len() > budget { output.truncate(floor_char_boundary(output, budget)); }
    else if output.len() < budget { output.push_str(&chunk[..floor_char_boundary(chunk, budget - output.len())]); }
    output.push_str(TRUNCATION_MARKER);
    false
}
fn emit_numbered_line(output: &mut String, last_emitted: &mut usize, ln: usize, text: &str) -> bool {
    *last_emitted = ln;
    append_excerpt_chunk_bounded(output, &format!("{ln}: {text}\n"), MAX_CONFLICT_EXCERPT_BYTES)
}
fn truncate_utf8_with_marker_forced(input: &str, max_bytes: usize, force_truncate: bool) -> (String, bool) {
    if !force_truncate && input.len() <= max_bytes { return (input.to_string(), false); }
    let end = floor_char_boundary(input, max_bytes.saturating_sub(TRUNCATION_MARKER.len()));
    (format!("{}{TRUNCATION_MARKER}", &input[..end]), true)
}

async fn read_conflict_excerpt(full_path: &Path) -> String {
    let Ok(file) = tokio::fs::File::open(full_path).await else { return String::new(); };
    let mut reader = tokio::io::BufReader::new(file);
    let mut pre_context: VecDeque<(usize, String)> = VecDeque::with_capacity(CONFLICT_CONTEXT_LINES + 1);
    let (mut output, mut fallback_head) = (String::new(), String::new());
    let (mut fallback_truncated, mut found_conflict, mut in_conflict) = (false, false, false);
    let (mut trailing_context, mut last_emitted, mut line_no) = (0usize, 0usize, 0usize);

    while let Ok(Some(line)) = read_bounded_line(&mut reader, MAX_CONFLICT_EXCERPT_LINE_BYTES).await {
        line_no += 1;
        if !found_conflict && !fallback_truncated {
            fallback_truncated = !append_excerpt_chunk_bounded(&mut fallback_head, &format!("{line_no}: {line}\n"), MAX_CONFLICT_EXCERPT_BYTES);
        }
        let (is_start, is_mid, is_end) = (line.starts_with("<<<<<<<"), line.starts_with("======="), line.starts_with(">>>>>>>"));
        if in_conflict {
            if !emit_numbered_line(&mut output, &mut last_emitted, line_no, &line) { return output; }
            if is_end { in_conflict = false; trailing_context = CONFLICT_CONTEXT_LINES; pre_context.clear(); }
        } else if is_start || is_mid || is_end {
            if !found_conflict { found_conflict = true; fallback_head = String::new(); }
            let first_ctx = pre_context.iter().find(|(ln, _)| *ln > last_emitted).map_or(line_no, |(ln, _)| *ln);
            if !output.is_empty() && last_emitted > 0 && first_ctx > last_emitted + 1
                && !append_excerpt_chunk_bounded(&mut output, "...\n", MAX_CONFLICT_EXCERPT_BYTES)
            { return output; }
            while let Some((ctx_no, ctx_text)) = pre_context.pop_front() {
                if ctx_no > last_emitted && !emit_numbered_line(&mut output, &mut last_emitted, ctx_no, &ctx_text) { return output; }
            }
            if !emit_numbered_line(&mut output, &mut last_emitted, line_no, &line) { return output; }
            in_conflict = is_start;
            trailing_context = if is_start { 0 } else { CONFLICT_CONTEXT_LINES };
        } else if trailing_context > 0 {
            if !emit_numbered_line(&mut output, &mut last_emitted, line_no, &line) { return output; }
            trailing_context -= 1;
        } else {
            if pre_context.len() == CONFLICT_CONTEXT_LINES { pre_context.pop_front(); }
            pre_context.push_back((line_no, line));
        }
    }
    if found_conflict { output } else { fallback_head }
}

async fn render_untracked_patch(full_path: &Path, rel_path: &str, max_bytes: usize) -> (String, bool) {
    let Ok(file) = tokio::fs::File::open(full_path).await else { return (String::new(), false); };
    let read_cap = max_bytes.saturating_add(4);
    let mut buf = Vec::with_capacity(read_cap.min(16 * 1024));
    if file.take(read_cap as u64 + 1).read_to_end(&mut buf).await.is_err() { return (String::new(), false); }
    let read_truncated = buf.len() > read_cap;
    if read_truncated { buf.truncate(read_cap); }

    let text_opt = match std::str::from_utf8(&buf) {
        Ok(s) => Some(s),
        Err(err) if read_truncated && err.error_len().is_none() => std::str::from_utf8(&buf[..err.valid_up_to()]).ok(),
        Err(_) => None,
    };
    let header = format!("diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\n");
    match text_opt {
        Some(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let mut out = format!("{header}--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{} @@\n", lines.len());
            let (mut cut_short, emit_cap) = (read_truncated, max_bytes.saturating_add(4));
            for line in lines {
                if out.len() > emit_cap { cut_short = true; break; }
                out.push('+'); out.push_str(line); out.push('\n');
            }
            let truncated = cut_short || out.len() > max_bytes;
            (out, truncated)
        }
        None => { let msg = format!("{header}Binary file {rel_path} added\n"); let cut = msg.len() > max_bytes; (msg, cut) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    fn touch_file(path: &Path) {
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).expect("create parent dirs"); }
        std::fs::write(path, b"").expect("write dummy git.exe");
    }

    #[test]
    fn resolve_git_prefers_runnable_ucrt64_over_broken_mingw64() {
        let tmp = TempDirGuard::new("lokiro-git-ucrt64");
        let cmd_git = tmp.0.join("cmd").join("git.exe");
        let mingw_git = tmp.0.join("mingw64").join("bin").join("git.exe");
        let ucrt_git = tmp.0.join("ucrt64").join("bin").join("git.exe");
        touch_file(&cmd_git);
        touch_file(&mingw_git);
        touch_file(&ucrt_git);

        let path_var = std::env::join_paths([tmp.0.join("cmd")]).expect("join PATH");
        let resolved = resolve_git_binary_from_path_with(&path_var, |p| p == ucrt_git || p == cmd_git);
        assert_eq!(resolved, ucrt_git);
    }

    #[test]
    fn resolve_git_falls_back_to_cmd_when_direct_binaries_fail() {
        let tmp = TempDirGuard::new("lokiro-git-fallback-cmd");
        let cmd_git = tmp.0.join("cmd").join("git.exe");
        let mingw_git = tmp.0.join("mingw64").join("bin").join("git.exe");
        let ucrt_git = tmp.0.join("ucrt64").join("bin").join("git.exe");
        touch_file(&cmd_git);
        touch_file(&mingw_git);
        touch_file(&ucrt_git);

        let path_var = std::env::join_paths([tmp.0.join("cmd")]).expect("join PATH");
        let resolved = resolve_git_binary_from_path_with(&path_var, |p| p == cmd_git);
        assert_eq!(resolved, cmd_git);
    }

    #[test]
    fn resolve_git_prefers_runnable_mingw64_when_ucrt64_absent() {
        let tmp = TempDirGuard::new("lokiro-git-legacy-mingw64");
        let cmd_git = tmp.0.join("cmd").join("git.exe");
        let mingw_git = tmp.0.join("mingw64").join("bin").join("git.exe");
        touch_file(&cmd_git);
        touch_file(&mingw_git);

        let path_var = std::env::join_paths([tmp.0.join("cmd")]).expect("join PATH");
        let resolved = resolve_git_binary_from_path_with(&path_var, |p| p == mingw_git || p == cmd_git);
        assert_eq!(resolved, mingw_git);
    }

    #[test]
    fn resolve_git_skips_non_runnable_first_path_entry() {
        let tmp = TempDirGuard::new("lokiro-git-skip-broken-path");
        let first_dir = tmp.0.join("broken");
        let second_dir = tmp.0.join("working");
        let first_git = first_dir.join("git.exe");
        let second_git = second_dir.join("git.exe");
        touch_file(&first_git);
        touch_file(&second_git);

        let path_var = std::env::join_paths([first_dir, second_dir]).expect("join PATH");
        let resolved = resolve_git_binary_from_path_with(&path_var, |p| p == second_git);
        assert_eq!(resolved, second_git);
    }
}
