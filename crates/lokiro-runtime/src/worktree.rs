//! Isolated Git worktree provisioning, diff capture, merge, and cross-platform cleanup.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};

use lokiro_core::{LokiroError, LokiroResult};

/// Default maximum patch size captured by [`WorktreeManager::capture_diff_summary`] (64 KiB).
pub const DEFAULT_MAX_PATCH_BYTES: usize = 64 * 1024;

/// Default maximum conflict excerpt size captured per conflicted file (8 KiB).
const MAX_CONFLICT_EXCERPT_BYTES: usize = 8 * 1024;

/// Number of context lines included before and after each conflict block in excerpts.
const CONFLICT_CONTEXT_LINES: usize = 3;

/// Maximum bytes retained for any single line while streaming conflict excerpts.
const MAX_CONFLICT_EXCERPT_LINE_BYTES: usize = 1024;

/// Maximum bytes retained from stderr when running bounded streaming Git commands.
const MAX_BOUNDED_STDERR_BYTES: usize = 8 * 1024;

/// Suffix appended when diff patches or conflict excerpts are truncated.
const TRUNCATION_MARKER: &str = "\n... [truncated]";

/// Metadata describing an active isolated Git worktree for a workflow task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo { pub repo_root: PathBuf, pub worktree_path: PathBuf, pub branch: String, pub base_ref: String }

/// Summary of preserved worktree/branch progress used to inject concrete resume context into prompts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct WorktreeResumeState {
    pub branch: Option<String>,
    pub head_sha: Option<String>,
    pub target_branch: String,
    pub commits_ahead: u64,
    pub recent_commit_subjects: Vec<String>,
    pub changed_files: Vec<String>,
    pub diff_stat: String,
    pub has_uncommitted_changes: bool,
}

/// Captured diff summary and bounded patch text from a task worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSummary { pub changed_files: Vec<String>, pub stat: String, pub patch: String, pub truncated: bool }

/// Details for a single conflicted file encountered while merging a worktree branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConflictedFileInfo { pub path: String, pub target_commits: Vec<String>, pub conflict_excerpt: String }

/// Structured details captured when merging a worktree branch into `target_branch` hits conflicts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeConflictDetails {
    pub branch: String,
    pub target_branch: String,
    pub merge_base_sha: Option<String>,
    pub target_head_sha: Option<String>,
    pub branch_head_sha: Option<String>,
    pub conflicted_files: Vec<ConflictedFileInfo>,
    pub raw_output: String,
}

/// Result of attempting to merge a task worktree branch into `target_branch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeWorktreeOutcome { Merged { merge_sha: String, merged_files: Vec<String>, branch_head_sha: Option<String> }, Conflict(MergeConflictDetails) }

/// Manages `.lokiro/worktrees/<run_short>/<task_short>` worktrees using `tokio::process::Command("git")`.
#[derive(Debug, Clone)]
pub struct WorktreeManager { max_patch_bytes: usize }

impl Default for WorktreeManager { fn default() -> Self { Self { max_patch_bytes: DEFAULT_MAX_PATCH_BYTES } } }

impl WorktreeManager {
    pub fn new() -> Self { Self::default() }

    pub fn with_max_patch_bytes(max_patch_bytes: usize) -> Self { Self { max_patch_bytes } }

    /// Creates an isolated Git worktree at `<repo_root>/.lokiro/worktrees/<run_short>/<task_short>`
    /// checked out on a new branch `lokiro/<run_short>/<task_short>`.
    ///
    /// Runs `git worktree prune` and handles stale worktree directories or pre-existing branches
    /// cleanly instead of failing when recreating a worktree for a retried step.
    pub async fn create_worktree(&self, repo_root: &Path, run_id: &str, task_id: &str, base_ref: Option<&str>) -> LokiroResult<WorktreeInfo> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let run_short = short_id(run_id);
        let task_short = short_id(task_id);

        let worktree_path = clean_root.join(".lokiro").join("worktrees").join(&run_short).join(&task_short);
        let branch = format!("lokiro/{run_short}/{task_short}");
        let resolved_base = match base_ref { Some(r) if !r.trim().is_empty() => r.trim().to_string(), _ => "HEAD".to_string() };

        let _ = exec_git(&clean_root, &["worktree", "prune"]).await;

        if worktree_path.exists() {
            if worktree_path.join(".git").exists()
                && let Some(checked_out) = run_git_optional_stdout(&worktree_path, &["rev-parse", "--abbrev-ref", "HEAD"]).await
                && checked_out == branch
            {
                return Ok(WorktreeInfo { repo_root: clean_root, worktree_path, branch, base_ref: resolved_base });
            }
            let wt_str = path_for_git(&worktree_path)?;
            let remove_res = exec_git(&clean_root, &["worktree", "remove", "--force", &wt_str]).await;
            if remove_res.map(|o| !o.status.success()).unwrap_or(true) && worktree_path.exists() {
                let _ = tokio::fs::remove_dir_all(&worktree_path).await;
            }
            let _ = exec_git(&clean_root, &["worktree", "prune"]).await;
        }

        if let Some(parent) = worktree_path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|err| { LokiroError::Runtime(format!("failed to create worktree parent directory {}: {err}", parent.display())) })?;
        }

        let worktree_str = path_for_git(&worktree_path)?;
        let branch_ref = format!("refs/heads/{branch}");
        let branch_exists = git_succeeds(&clean_root, &["show-ref", "--verify", "--quiet", &branch_ref]).await;

        if branch_exists {
            if run_git(&clean_root, &["worktree", "add", &worktree_str, &branch]).await.is_err() {
                let _ = exec_git(&clean_root, &["worktree", "prune"]).await;
                if run_git(&clean_root, &["worktree", "add", &worktree_str, &branch]).await.is_err() {
                    run_git(&clean_root, &["worktree", "add", "-B", &branch, &worktree_str, &resolved_base]).await?;
                }
            }
        } else {
            run_git(&clean_root, &["worktree", "add", "-b", &branch, &worktree_str, &resolved_base]).await?;
        }

        Ok(WorktreeInfo { repo_root: clean_root, worktree_path, branch, base_ref: resolved_base })
    }

    /// Safely stages and commits partial uncommitted/untracked changes in `worktree_path` as a
    /// checkpoint commit before pausing, failing, or cancelling a stalled step.
    ///
    /// Returns `Ok(None)` if `worktree_path` does not exist, is not a Git worktree, has unresolved
    /// merge conflicts, or has no uncommitted/untracked changes.
    pub async fn checkpoint_worktree_changes(&self, worktree_path: &Path, message: &str) -> LokiroResult<Option<String>> {
        stage_and_commit_worktree(
            worktree_path,
            message,
            "lokiro(checkpoint): save partial worktree progress",
            "Lokiro Checkpoint",
            "lokiro-checkpoint@local",
            true,
        )
        .await
    }

    /// Adopts preserved worktree/branch progress from a prior stalled/interrupted run when
    /// available, checkpointing any uncommitted edits in `prior_worktree_path` first, and creates
    /// the new run's worktree branch (`lokiro/<new_run>/<task>`) from that prior branch/commit.
    ///
    /// Falls back cleanly to creating a fresh worktree from `base_ref` (`HEAD`) when no valid
    /// prior worktree or branch exists. Returns `(WorktreeInfo, resumed_from_prior)`.
    pub async fn adopt_or_create_worktree(
        &self,
        repo_root: &Path,
        run_id: &str,
        task_id: &str,
        prior_worktree_path: Option<&Path>,
        prior_branch: Option<&str>,
        base_ref: Option<&str>,
    ) -> LokiroResult<(WorktreeInfo, bool)> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let run_short = short_id(run_id);
        let task_short = short_id(task_id);
        let target_worktree_path = clean_root.join(".lokiro").join("worktrees").join(&run_short).join(&task_short);
        let target_branch = format!("lokiro/{run_short}/{task_short}");

        let _ = exec_git(&clean_root, &["worktree", "prune"]).await;

        let mut prior_head_sha: Option<String> = None;
        let mut prior_checked_out_branch: Option<String> = None;

        if let Some(raw_prior_wt) = prior_worktree_path {
            let clean_prior_wt = strip_windows_verbatim_prefix(raw_prior_wt);
            if clean_prior_wt.exists() && clean_prior_wt.join(".git").exists() {
                let _ = self
                    .checkpoint_worktree_changes(
                        &clean_prior_wt,
                        &format!("lokiro(checkpoint): preserve partial progress before resuming {task_short}"),
                    )
                    .await?;
                prior_head_sha = run_git_optional_stdout(&clean_prior_wt, &["rev-parse", "--verify", "HEAD"]).await;
                prior_checked_out_branch = run_git_optional_stdout(&clean_prior_wt, &["rev-parse", "--abbrev-ref", "HEAD"])
                    .await
                    .filter(|b| b != "HEAD");

                if clean_prior_wt == target_worktree_path {
                    let effective_branch = prior_checked_out_branch
                        .clone()
                        .or_else(|| prior_branch.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
                        .unwrap_or_else(|| target_branch.clone());
                    let effective_base = base_ref
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "HEAD".to_string());
                    return Ok((
                        WorktreeInfo {
                            repo_root: clean_root,
                            worktree_path: clean_prior_wt,
                            branch: effective_branch,
                            base_ref: effective_base,
                        },
                        true,
                    ));
                }
            }
        }

        let mut candidate_refs: Vec<String> = Vec::new();
        if let Some(b) = prior_branch.map(str::trim).filter(|s| !s.is_empty()) {
            candidate_refs.push(b.to_string());
        }
        if let Some(b) = prior_checked_out_branch.filter(|b| !candidate_refs.contains(b)) {
            candidate_refs.push(b);
        }
        if let Some(sha) = prior_head_sha.filter(|s| !candidate_refs.contains(s)) {
            candidate_refs.push(sha);
        }

        for candidate in candidate_refs {
            let ref_exists = git_succeeds(&clean_root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{candidate}")]).await
                || git_succeeds(&clean_root, &["rev-parse", "--verify", "--quiet", &format!("{candidate}^{{commit}}")]).await;
            if ref_exists {
                let info = self.create_worktree(&clean_root, run_id, task_id, Some(&candidate)).await?;
                return Ok((info, true));
            }
        }

        let info = self.create_worktree(&clean_root, run_id, task_id, base_ref).await?;
        Ok((info, false))
    }

    /// Captures commits ahead count, recent commit subjects, changed files, and diff stat for a
    /// resumed worktree relative to `target_branch` so orchestrators can inject concrete resume context.
    pub async fn describe_resume_state(&self, worktree_path: &Path, target_branch: &str) -> LokiroResult<WorktreeResumeState> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let target = {
            let t = target_branch.trim();
            if t.is_empty() { "HEAD" } else { t }
        };
        if !clean_wt.exists() || !clean_wt.join(".git").exists() {
            return Ok(WorktreeResumeState { target_branch: target.to_string(), ..WorktreeResumeState::default() });
        }

        let branch = run_git_non_empty_stdout(&clean_wt, &["rev-parse", "--abbrev-ref", "HEAD"])
            .await
            .ok()
            .filter(|b| b != "HEAD");
        let head_sha = run_git_non_empty_stdout(&clean_wt, &["rev-parse", "--verify", "HEAD"]).await.ok();
        let target_valid = git_succeeds(&clean_wt, &["rev-parse", "--verify", "--quiet", target]).await;

        let mut commits_ahead: u64 = 0;
        let mut recent_commit_subjects = Vec::new();
        let mut changed_files = Vec::new();
        let mut untracked_files = Vec::new();
        let mut has_uncommitted_changes = false;

        if let Ok(status_out) = exec_git_uncached(&clean_wt, &["status", "--porcelain", "-uall"]).await
            && status_out.status.success()
        {
            for line in String::from_utf8_lossy(&status_out.stdout).lines() {
                if line.len() < 4 { continue; }
                has_uncommitted_changes = true;
                let code = &line[..2];
                let raw_path = line[3..].trim();
                let path = raw_path
                    .split_once(" -> ")
                    .map(|(_, new_p)| unquote_git_path(new_p))
                    .unwrap_or_else(|| unquote_git_path(raw_path));
                if !path.is_empty() {
                    if !changed_files.contains(&path) { changed_files.push(path.clone()); }
                    if code == "??" && !untracked_files.contains(&path) { untracked_files.push(path); }
                }
            }
        }

        if !has_uncommitted_changes {
            let has_tracked_diff = !git_succeeds(&clean_wt, &["diff", "--quiet", "HEAD"]).await;
            let has_untracked = !has_tracked_diff
                && exec_git_uncached(&clean_wt, &["ls-files", "--others", "--exclude-standard"])
                    .await
                    .map(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
                    .unwrap_or(false);
            has_uncommitted_changes = has_tracked_diff || has_untracked;
        }

        if let Ok(other_out) = exec_git_uncached(&clean_wt, &["ls-files", "--others", "--exclude-standard"]).await
            && other_out.status.success()
        {
            for line in String::from_utf8_lossy(&other_out.stdout).lines() {
                let p = unquote_git_path(line);
                if !p.is_empty() {
                    if !changed_files.contains(&p) { changed_files.push(p.clone()); }
                    if !untracked_files.contains(&p) { untracked_files.push(p); }
                }
            }
        }

        let mut diff_stat = String::new();
        if target_valid {
            let rev_range = format!("{target}..HEAD");
            if let Ok(count_text) = run_git_non_empty_stdout(&clean_wt, &["rev-list", "--count", &rev_range]).await {
                commits_ahead = count_text.parse::<u64>().unwrap_or(0);
            }
            if commits_ahead > 0
                && let Ok(subjects_raw) = run_git_non_empty_stdout(&clean_wt, &["-c", "core.fscache=false", "-c", "core.quotepath=false", "log", "-n", "10", "--format=%s", &rev_range]).await
            {
                for line in subjects_raw.lines() {
                    let s = line.trim();
                    if !s.is_empty() { recent_commit_subjects.push(s.to_string()); }
                }
            }
            if let Ok(names_out) = exec_git_uncached(&clean_wt, &["diff", "--name-only", target]).await
                && names_out.status.success()
            {
                for line in String::from_utf8_lossy(&names_out.stdout).lines() {
                    let p = unquote_git_path(line);
                    if !p.is_empty() && !changed_files.contains(&p) { changed_files.push(p); }
                }
            }
            if let Ok(stat_out) = exec_git_uncached(&clean_wt, &["diff", "--stat", target]).await
                && stat_out.status.success()
            {
                diff_stat = String::from_utf8_lossy(&stat_out.stdout).trim_end().to_string();
            }
        } else {
            let summary = self.capture_diff_summary(&clean_wt).await?;
            for f in summary.changed_files {
                if !changed_files.contains(&f) { changed_files.push(f); }
            }
            diff_stat = summary.stat;
        }

        if !untracked_files.is_empty() {
            if !diff_stat.is_empty() { diff_stat.push('\n'); }
            for uf in &untracked_files {
                if !diff_stat.contains(uf) {
                    diff_stat.push_str(&format!(" {uf} | (new untracked file)\n"));
                }
            }
            diff_stat = diff_stat.trim_end().to_string();
        }

        Ok(WorktreeResumeState {
            branch,
            head_sha,
            target_branch: target.to_string(),
            commits_ahead,
            recent_commit_subjects,
            changed_files,
            diff_stat,
            has_uncommitted_changes,
        })
    }

    /// Captures changed files, `git diff --stat`, and a bounded unified patch from `worktree_path`.
    ///
    /// Includes both tracked modifications (staged or unstaged against `HEAD`) and newly added
    /// untracked files without mutating the Git index.
    pub async fn capture_diff_summary(&self, worktree_path: &Path) -> LokiroResult<DiffSummary> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);

        let has_head = git_succeeds(&clean_wt, &["rev-parse", "--verify", "HEAD"]).await;

        let status_out = run_git(&clean_wt, &["-c", "core.fscache=false", "-c", "core.quotepath=false", "status", "--porcelain", "-uall"]).await?;
        let status_text = String::from_utf8_lossy(&status_out.stdout);

        let mut changed_files = Vec::new();
        let mut untracked_files = Vec::new();
        for line in status_text.lines() {
            if line.len() < 4 { continue; }
            let code = &line[..2];
            let raw_path = line[3..].trim();
            let path = if let Some((_, new_path)) = raw_path.split_once(" -> ") { unquote_git_path(new_path) } else { unquote_git_path(raw_path) };
            if !changed_files.contains(&path) { changed_files.push(path.clone()); }
            if code == "??" && !untracked_files.contains(&path) { untracked_files.push(path); }
        }

        // Belt-and-suspenders on Windows where `git status` can occasionally skip rapid writes:
        // cross-check tracked diffs and untracked files directly.
        let tracked_args: &[&str] = if has_head { &["diff", "HEAD", "--name-only"] } else { &["diff", "--name-only"] };
        if let Ok(tracked_out) = run_git_uncached(&clean_wt, tracked_args).await {
            for line in String::from_utf8_lossy(&tracked_out.stdout).lines() {
                let p = unquote_git_path(line);
                if !p.is_empty() && !changed_files.contains(&p) { changed_files.push(p); }
            }
        }
        if let Ok(other_out) = run_git_uncached(&clean_wt, &["ls-files", "--others", "--exclude-standard"]).await {
            for line in String::from_utf8_lossy(&other_out.stdout).lines() {
                let p = unquote_git_path(line);
                if !p.is_empty() {
                    if !changed_files.contains(&p) { changed_files.push(p.clone()); }
                    if !untracked_files.contains(&p) { untracked_files.push(p); }
                }
            }
        }

        let has_tracked_changes = changed_files.iter().any(|p| !untracked_files.contains(p));

        let mut stat = if has_tracked_changes {
            let stat_args: &[&str] = if has_head { &["diff", "HEAD", "--stat"] } else { &["diff", "--stat"] };
            let stat_out = run_git_uncached(&clean_wt, stat_args).await?;
            String::from_utf8_lossy(&stat_out.stdout).trim_end().to_string()
        } else { String::new() };

        if !untracked_files.is_empty() {
            if !stat.is_empty() { stat.push('\n'); }
            for uf in &untracked_files { stat.push_str(&format!(" {uf} | (new untracked file)\n")); }
            stat = stat.trim_end().to_string();
        }

        let (mut patch, mut cut_short) = if has_tracked_changes {
            let diff_args: &[&str] = if has_head {
                &["-c", "core.fscache=false", "-c", "core.quotepath=false", "diff", "HEAD"]
            } else { &["-c", "core.fscache=false", "-c", "core.quotepath=false", "diff"] };
            run_git_bounded_stdout(&clean_wt, diff_args, self.max_patch_bytes).await?
        } else { (String::new(), false) };

        for uf in &untracked_files {
            if cut_short || patch.len() > self.max_patch_bytes { cut_short = true; break; }
            let remaining_budget = self.max_patch_bytes.saturating_sub(patch.len());
            let file_path = clean_wt.join(uf);
            let (synthetic, file_cut_short) =
                render_untracked_patch(&file_path, uf, remaining_budget).await;
            if !synthetic.is_empty() { if !patch.is_empty() && !patch.ends_with('\n') { patch.push('\n'); } patch.push_str(&synthetic); }
            if file_cut_short { cut_short = true; break; }
        }

        let (bounded_patch, truncated) =
            truncate_utf8_with_marker_forced(&patch, self.max_patch_bytes, cut_short);

        Ok(DiffSummary { changed_files, stat, patch: bounded_patch, truncated })
    }

    /// Stages and commits all pending changes in `worktree_path`. Returns `None` if working tree is clean.
    pub async fn commit_worktree_changes(&self, worktree_path: &Path, message: &str) -> LokiroResult<Option<String>> {
        stage_and_commit_worktree(
            worktree_path,
            message,
            "lokiro: commit worktree changes",
            "Lokiro Worker",
            "lokiro-worker@local",
            false,
        )
        .await
    }

    /// Returns workspace-relative paths with uncommitted modifications or untracked files in
    /// `repo_root` (excluding `.lokiro/`). Returns empty if not a Git repo or working tree is clean.
    pub async fn list_dirty_paths(&self, repo_root: &Path) -> Vec<String> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        if !clean_root.join(".git").exists() { return Vec::new(); }
        let mut dirty = Vec::new();
        let mut push_path = |raw: &str| {
            let path = unquote_git_path(raw);
            if !path.is_empty()
                && !path.starts_with(".lokiro/")
                && path != ".lokiro"
                && !dirty.contains(&path)
            { dirty.push(path); }
        };

        if let Ok(out) = exec_git_uncached(&clean_root, &["status", "--porcelain", "-uall"]).await
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if line.len() < 4 { continue; }
                let raw_path = line[3..].trim();
                let candidate = raw_path.split_once(" -> ").map(|(_, new_path)| new_path).unwrap_or(raw_path);
                push_path(candidate);
            }
        }

        // Cross-check tracked diffs and untracked files directly (guards against Windows rapid-write stat cache).
        for args in [&["diff", "HEAD", "--name-only"][..], &["ls-files", "--others", "--exclude-standard"][..]] {
            if let Ok(out) = exec_git_uncached(&clean_root, args).await && out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() { push_path(line); }
            }
        }

        dirty
    }

    /// Returns `true` if `branch` has at least one commit ahead of `target_branch`.
    pub async fn has_commits_ahead(&self, repo_root: &Path, branch: &str, target_branch: &str) -> bool {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        exec_git(&clean_root, &["merge-base", "--is-ancestor", branch, target_branch])
            .await
            .is_ok_and(|out| out.status.code() == Some(1))
    }

    /// Returns `true` if `branch` is already an ancestor of (i.e. merged into) `target_branch`.
    pub async fn is_branch_merged_into(&self, repo_root: &Path, branch: &str, target_branch: &str) -> bool {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        git_succeeds(&clean_root, &["merge-base", "--is-ancestor", branch, target_branch]).await
    }

    /// Returns `true` if `target_branch` is already an ancestor of `HEAD` inside `worktree_path`.
    pub async fn is_target_merged_into_worktree(&self, worktree_path: &Path, target_branch: &str) -> bool {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        git_succeeds(&clean_wt, &["merge-base", "--is-ancestor", target_branch, "HEAD"]).await
    }

    /// Merges `branch` into `target_branch` in `repo_root` and returns either the resulting commit
    /// metadata or structured [`MergeConflictDetails`] while keeping `repo_root` clean on conflict.
    pub async fn merge_worktree_to_base_detailed(&self, repo_root: &Path, branch: &str, target_branch: &str) -> LokiroResult<MergeWorktreeOutcome> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let current_branch = if let Ok(head_raw) =
            std::fs::read_to_string(clean_root.join(".git").join("HEAD"))
            && let Some(ref_part) = head_raw.trim().strip_prefix("ref:")
            && let Some(branch_name) = ref_part.trim().strip_prefix("refs/heads/")
            && !branch_name.is_empty()
        { branch_name.to_string() } else { run_git_non_empty_stdout(&clean_root, &["rev-parse", "--abbrev-ref", "HEAD"]).await? };

        if current_branch != target_branch { run_git(&clean_root, &["checkout", target_branch]).await?; }

        let (target_head_sha, branch_head_sha) = match exec_git(&clean_root, &["rev-parse", "--verify", "HEAD", branch]).await
        {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                let mut lines = text.lines().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
                match (lines.next(), lines.next()) {
                    (Some(t), Some(b)) => (Some(t), Some(b)), _ => (run_git_non_empty_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await.ok(), run_git_non_empty_stdout(&clean_root, &["rev-parse", "--verify", branch]).await.ok()),
                }
            }
            _ => (run_git_non_empty_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await.ok(), run_git_non_empty_stdout(&clean_root, &["rev-parse", "--verify", branch]).await.ok()),
        };

        // Idempotent fast-path: if `branch` is already an ancestor of `target_branch`
        // (e.g., already merged by a parent roll-up or retry), return Merged cleanly.
        if self.is_branch_merged_into(&clean_root, branch, target_branch).await
        {
            let merge_sha = match target_head_sha {
                Some(sha) => sha,
                None => run_git_non_empty_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await.map_err(|_| { LokiroError::Runtime(format!("git rev-parse --verify HEAD returned empty SHA for already-merged '{branch}' into '{target_branch}'")) })?,
            };
            return Ok(MergeWorktreeOutcome::Merged { merge_sha, merged_files: Vec::new(), branch_head_sha, });
        }

        let merge_base_sha =
            run_git_optional_stdout(&clean_root, &["merge-base", "HEAD", branch]).await;

        let merge_msg = format!("Merge lokiro worktree branch {branch}");
        let merge_res = exec_git(&clean_root, &["merge", "--no-ff", branch, "-m", &merge_msg]).await?;

        if !merge_res.status.success() {
            let unmerged_paths = list_unmerged_paths(&clean_root).await;
            let stderr = String::from_utf8_lossy(&merge_res.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&merge_res.stdout).trim().to_string();
            let raw_output = [stdout.as_str(), stderr.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");

            if unmerged_paths.is_empty() {
                abort_merge_if_in_progress(&clean_root).await;
                return Err(LokiroError::Conflict(format!("merge conflict merging '{branch}' into '{target_branch}': {raw_output}")));
            }

            let mut commits_by_path = list_target_commits_for_paths(&clean_root, merge_base_sha.as_deref(), target_head_sha.as_deref(), &unmerged_paths).await;

            let mut conflicted_files = Vec::with_capacity(unmerged_paths.len());
            for path in unmerged_paths {
                let conflict_excerpt = read_conflict_excerpt(&clean_root.join(&path)).await;
                let target_commits = commits_by_path.remove(&path).unwrap_or_default();
                conflicted_files.push(ConflictedFileInfo { path, target_commits, conflict_excerpt });
            }

            // Always leave `repo_root` completely clean after extracting conflict metadata.
            abort_merge_if_in_progress(&clean_root).await;

            return Ok(MergeWorktreeOutcome::Conflict(MergeConflictDetails { branch: branch.to_string(), target_branch: target_branch.to_string(), merge_base_sha, target_head_sha, branch_head_sha, conflicted_files, raw_output }));
        }

        let merge_sha = run_git_non_empty_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await.map_err(|_| { LokiroError::Runtime(format!("git rev-parse --verify HEAD returned empty SHA after merging '{branch}' into '{target_branch}'")) })?;

        let merged_files =
            list_merged_files(&clean_root, target_head_sha.as_deref(), &merge_sha).await;

        Ok(MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha, })
    }

    /// Merges `branch` into `target_branch` in `repo_root` and returns the resulting commit SHA.
    pub async fn merge_worktree_to_base(&self, repo_root: &Path, branch: &str, target_branch: &str) -> LokiroResult<String> {
        match self.merge_worktree_to_base_detailed(repo_root, branch, target_branch).await?
        { MergeWorktreeOutcome::Merged { merge_sha, .. } => Ok(merge_sha), MergeWorktreeOutcome::Conflict(details) => Err(LokiroError::Conflict(format!("merge conflict merging '{branch}' into '{target_branch}': {}", details.raw_output))) }
    }

    /// Starts an isolated merge of `target_branch` inside `worktree_path` without committing so
    /// conflicting agents can resolve conflict markers inside the task's worktree.
    /// Returns the unmerged file paths (empty if `target_branch` merged cleanly or was already
    /// committed into the worktree with zero remaining conflict markers).
    pub async fn prepare_conflict_resolution_worktree(&self, worktree_path: &Path, target_branch: &str) -> LokiroResult<Vec<String>> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let has_merge_head = match has_merge_in_progress(&clean_wt).await { Some(in_progress) => in_progress, None => git_succeeds(&clean_wt, &["rev-parse", "--verify", "MERGE_HEAD"]).await };
        if !has_merge_head
            && self.is_target_merged_into_worktree(&clean_wt, target_branch).await
        {
            let candidate_paths =
                list_worktree_changed_vs_target_paths(&clean_wt, target_branch).await;
            let remaining = self.find_remaining_conflict_markers(&clean_wt, &candidate_paths).await?;
            return Ok(remaining);
        }

        abort_merge_if_in_progress(&clean_wt).await;
        let out = exec_git(&clean_wt, &["merge", "--no-commit", "--no-ff", target_branch]).await?;
        let unmerged = list_unmerged_paths(&clean_wt).await;
        if !out.status.success() && unmerged.is_empty() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            return Err(LokiroError::Runtime(format!("failed to prepare conflict resolution in {}: {} {}", clean_wt.display(), stdout.trim(), stderr.trim())));
        }
        Ok(unmerged)
    }

    /// Best-effort abort of any in-progress merge inside `worktree_path`.
    pub async fn abort_worktree_merge(&self, worktree_path: &Path) -> LokiroResult<()> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        abort_merge_if_in_progress(&clean_wt).await;
        Ok(())
    }

    /// Scans `paths` and any currently unmerged files inside `worktree_path` for remaining Git
    /// conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`).
    pub async fn find_remaining_conflict_markers(&self, worktree_path: &Path, paths: &[String]) -> LokiroResult<Vec<String>> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let mut check_paths = list_unmerged_paths(&clean_wt).await;
        for p in paths { if !check_paths.contains(p) { check_paths.push(p.clone()); } }

        let mut remaining = Vec::new();
        for rel in check_paths { let full = clean_wt.join(&rel); if file_has_conflict_markers(&full).await { remaining.push(rel); } }
        Ok(remaining)
    }

    /// Stages resolved files inside `worktree_path` and commits the merge resolution, returning `HEAD` SHA.
    ///
    /// Cleanly supports:
    /// - active `MERGE_HEAD` merge commits (even when the resolved tree matches one side identically),
    /// - agent-precommitted conflict merges (no `MERGE_HEAD`, clean working tree) by returning `HEAD`, and
    /// - follow-up edits made on top of a precommitted merge.
    pub async fn commit_conflict_resolution(&self, worktree_path: &Path, message: &str) -> LokiroResult<String> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let has_merge_head = match has_merge_in_progress(&clean_wt).await { Some(in_progress) => in_progress, None => git_succeeds(&clean_wt, &["rev-parse", "--verify", "MERGE_HEAD"]).await };
        run_git(&clean_wt, &["add", "-A"]).await?;

        if has_merge_head { run_git(&clean_wt, &["commit", "-m", message]).await?; } else {
            let has_staged_diff = !git_succeeds(&clean_wt, &["diff", "--cached", "--quiet"]).await;
            if has_staged_diff { run_git(&clean_wt, &["commit", "-m", message]).await?; }
        }

        run_git_non_empty_stdout(&clean_wt, &["rev-parse", "--verify", "HEAD"]).await
    }

    /// Captures a bounded unified diff of `paths` in `worktree_path` against `target_branch`
    /// for counterparty review & sign-off.
    pub async fn capture_conflict_resolution_diff(&self, worktree_path: &Path, target_branch: &str, paths: &[String]) -> LokiroResult<String> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let mut owned_args = vec!["-c".to_string(), "core.fscache=false".to_string(), "-c".to_string(), "core.quotepath=false".to_string(), "diff".to_string(), target_branch.to_string()];
        if !paths.is_empty() { owned_args.push("--".to_string()); owned_args.extend(paths.iter().cloned()); }
        let refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
        let (text, cut_short) =
            run_git_bounded_stdout(&clean_wt, &refs, self.max_patch_bytes).await?;
        let (bounded, _) =
            truncate_utf8_with_marker_forced(&text, self.max_patch_bytes, cut_short);
        Ok(bounded)
    }

    /// Removes the worktree directory (safely on Windows and Unix) and optionally deletes `branch`.
    pub async fn cleanup_worktree(&self, repo_root: &Path, worktree_path: &Path, branch: Option<&str>) -> LokiroResult<()> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let wt_str = path_for_git(&clean_wt)?;

        let remove_res =
            exec_git(&clean_root, &["worktree", "remove", "--force", &wt_str]).await?;

        if !remove_res.status.success() && clean_wt.exists() {
            // Windows can occasionally fail `git worktree remove` or hold transient file handles
            // (`os error 32`); retry briefly before falling back to an error.
            let mut last_err = None;
            for attempt in 0..5 {
                match tokio::fs::remove_dir_all(&clean_wt).await {
                    Ok(()) => {
                        last_err = None;
                        break;
                    }
                    Err(err) => {
                        last_err = Some(err);
                        if !clean_wt.exists() {
                            last_err = None;
                            break;
                        }
                        if attempt < 4 {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    }
                }
            }
            if let Some(err) = last_err {
                return Err(LokiroError::Runtime(format!(
                    "failed to remove worktree directory {}: {err}",
                    clean_wt.display()
                )));
            }
        }

        let _ = run_git(&clean_root, &["worktree", "prune"]).await;

        if let Some(branch_name) = branch {
            let exists =
                git_succeeds(&clean_root, &["show-ref", "--verify", &format!("refs/heads/{branch_name}")]).await;
            if exists { run_git(&clean_root, &["branch", "-D", branch_name]).await?; }
        }

        Ok(())
    }

    /// Cleans up all worktrees created under `.lokiro/worktrees/<run_short>`.
    pub async fn cleanup_run_worktrees(&self, repo_root: &Path, run_id: &str) -> LokiroResult<()> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let run_short = short_id(run_id);
        let run_dir = clean_root.join(".lokiro").join("worktrees").join(&run_short);

        if !run_dir.exists() { return Ok(()); }

        let mut entries = tokio::fs::read_dir(&run_dir).await.map_err(|err| { LokiroError::Runtime(format!("failed to read {}: {err}", run_dir.display())) })?;

        while let Some(entry) = entries.next_entry().await.map_err(|err| {
            LokiroError::Runtime(format!("failed to iterate {}: {err}", run_dir.display()))
        })? {
            let path = entry.path();
            if path.is_dir() {
                let task_short = entry.file_name().to_string_lossy().into_owned();
                let branch = format!("lokiro/{run_short}/{task_short}");
                self.cleanup_worktree(&clean_root, &path, Some(&branch)).await?;
            }
        }

        let _ = tokio::fs::remove_dir(&run_dir).await;
        Ok(())
    }
}

pub use lokiro_core::short_id;

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") { return PathBuf::from(stripped); }
    }
    path.to_path_buf()
}

fn path_for_git(path: &Path) -> LokiroResult<String> {
    let clean = strip_windows_verbatim_prefix(path);
    clean.to_str().map(|s| s.replace('\\', "/")).ok_or_else(|| LokiroError::Runtime(format!("non-UTF-8 path: {}", path.display())))
}

async fn stage_and_commit_worktree(
    worktree_path: &Path,
    message: &str,
    default_msg: &str,
    fallback_user_name: &str,
    fallback_user_email: &str,
    skip_if_unmerged: bool,
) -> LokiroResult<Option<String>> {
    let clean_wt = strip_windows_verbatim_prefix(worktree_path);
    if !clean_wt.exists() || !clean_wt.join(".git").exists() {
        return Ok(None);
    }
    if skip_if_unmerged && !list_unmerged_paths(&clean_wt).await.is_empty() {
        return Ok(None);
    }

    run_git_uncached(&clean_wt, &["add", "-A"]).await?;
    let staged_status = exec_git(&clean_wt, &["diff", "--cached", "--quiet"]).await?;
    match staged_status.status.code() {
        Some(0) => return Ok(None),
        Some(1) => {}
        other => {
            let stderr = String::from_utf8_lossy(&staged_status.stderr);
            let stdout = String::from_utf8_lossy(&staged_status.stdout);
            return Err(LokiroError::Runtime(format!(
                "git diff --cached --quiet failed (status {other:?}): {} {}",
                stdout.trim(),
                stderr.trim()
            )));
        }
    }

    let commit_msg = {
        let trimmed = message.trim();
        if trimmed.is_empty() { default_msg } else { trimmed }
    };

    let has_user_name = run_git_optional_stdout(&clean_wt, &["config", "--get", "user.name"]).await.is_some();
    let has_user_email = run_git_optional_stdout(&clean_wt, &["config", "--get", "user.email"]).await.is_some();
    let name_override = format!("user.name={fallback_user_name}");
    let email_override = format!("user.email={fallback_user_email}");
    let mut args: Vec<&str> = Vec::new();
    if !has_user_name {
        args.extend(["-c", name_override.as_str()]);
    }
    if !has_user_email {
        args.extend(["-c", email_override.as_str()]);
    }
    args.extend(["commit", "--no-verify", "-m", commit_msg]);

    run_git(&clean_wt, &args).await?;
    let sha = run_git_non_empty_stdout(&clean_wt, &["rev-parse", "--verify", "HEAD"]).await?;
    Ok(Some(sha))
}

pub fn resolve_git_binary() -> &'static Path {
    static GIT_BIN: OnceLock<PathBuf> = OnceLock::new();
    GIT_BIN.get_or_init(|| {
        #[cfg(windows)]
        {
            if let Some(path_var) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&path_var) {
                    let candidate = dir.join("git.exe");
                    if !candidate.is_file() { continue; }
                    // Git for Windows' `cmd/git.exe` wrapper can intermittently flush empty stdout
                    // on exit 0; prefer the underlying `mingw64/bin/git.exe` when available.
                    if dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("cmd"))
                        && let Some(git_root) = dir.parent()
                    { let mingw_git = git_root.join("mingw64").join("bin").join("git.exe"); if mingw_git.is_file() { return mingw_git; } }
                    return candidate;
                }
            }
        }
        PathBuf::from("git")
    })
}

async fn exec_git_uncached(cwd: &Path, args: &[&str]) -> LokiroResult<std::process::Output> {
    let mut full = Vec::with_capacity(args.len() + 4);
    full.extend_from_slice(&["-c", "core.fscache=false", "-c", "core.quotepath=false"]);
    full.extend_from_slice(args);
    exec_git(cwd, &full).await
}

async fn run_git_uncached(cwd: &Path, args: &[&str]) -> LokiroResult<std::process::Output> {
    let mut full = Vec::with_capacity(args.len() + 4);
    full.extend_from_slice(&["-c", "core.fscache=false", "-c", "core.quotepath=false"]);
    full.extend_from_slice(args);
    run_git(cwd, &full).await
}

async fn exec_git(cwd: &Path, args: &[&str]) -> LokiroResult<std::process::Output> {
    let cwd_owned = cwd.to_path_buf();
    let args_owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let args_desc = args_owned.join(" ");
    let git_bin = resolve_git_binary();

    tokio::task::spawn_blocking(move || {
        std::process::Command::new(git_bin).args(&args_owned).current_dir(&cwd_owned).output()
    }).await.map_err(|err| LokiroError::Runtime(format!("git task join failed for {args_desc}: {err}")))?
    .map_err(|err| LokiroError::Runtime(format!("failed to execute git {args_desc}: {err}")))
}

async fn run_git(cwd: &Path, args: &[&str]) -> LokiroResult<std::process::Output> {
    let output = exec_git(cwd, args).await?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(LokiroError::Runtime(format!("git {} failed (status {:?}): {} {}", args.join(" "), output.status.code(), stdout.trim(), stderr.trim())));
    }

    Ok(output)
}

async fn run_git_non_empty_stdout(cwd: &Path, args: &[&str]) -> LokiroResult<String> {
    // Git for Windows wrapper (`cmd/git.exe`) can intermittently flush an empty stdout with exit 0;
    // retry commands that are guaranteed to return non-empty output (e.g. `rev-parse`, `rev-list --count`).
    for _ in 0..4 {
        let output = run_git(cwd, args).await?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !text.is_empty() { return Ok(text); }
    }
    Err(LokiroError::Runtime(format!("git {} returned empty stdout after retries", args.join(" "))))
}

async fn git_succeeds(cwd: &Path, args: &[&str]) -> bool { exec_git(cwd, args).await.map(|out| out.status.success()).unwrap_or(false) }

async fn run_git_optional_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = exec_git(cwd, args).await.ok()?;
    if !out.status.success() { return None; }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

async fn list_unmerged_paths(cwd: &Path) -> Vec<String> {
    let Ok(out) = exec_git(cwd, &["-c", "core.fscache=false", "-c", "core.quotepath=false", "diff", "--name-only", "--diff-filter=U"]).await
    else { return Vec::new(); };
    if !out.status.success() { return Vec::new(); }
    let mut paths = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let p = unquote_git_path(line);
        if !p.is_empty() && !paths.contains(&p) { paths.push(p); }
    }
    paths
}

async fn list_merged_files(cwd: &Path, target_head_sha: Option<&str>, merge_sha: &str) -> Vec<String> {
    let args: Vec<String> = if let Some(base) = target_head_sha {
        vec!["-c".into(), "core.quotepath=false".into(), "diff".into(), "--name-only".into(), format!("{base}..{merge_sha}")]
    } else { vec!["-c".into(), "core.quotepath=false".into(), "diff-tree".into(), "--no-commit-id".into(), "--name-only".into(), "-r".into(), "-m".into(), "--first-parent".into(), merge_sha.into()] };
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    for attempt in 0..3 {
        let Ok(out) = exec_git(cwd, &refs).await else { return Vec::new(); };
        if !out.status.success() { return Vec::new(); }
        let files: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(unquote_git_path).filter(|p| !p.is_empty()).collect();
        if !files.is_empty() || target_head_sha == Some(merge_sha) || attempt == 2 { return files; }
    }
    Vec::new()
}

async fn list_worktree_changed_vs_target_paths(cwd: &Path, target_branch: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let rev_range = format!("{target_branch}..HEAD");
    if let Ok(out) = exec_git(cwd, &["-c", "core.fscache=false", "-c", "core.quotepath=false", "diff", "--name-only", &rev_range]).await
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let p = unquote_git_path(line);
            if !p.is_empty() && !paths.contains(&p) { paths.push(p); }
        }
    }

    if let Ok(out) = exec_git(cwd, &["-c", "core.fscache=false", "-c", "core.quotepath=false", "status", "--porcelain"]).await
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.len() < 4 { continue; }
            let raw_path = line[3..].trim();
            let effective = raw_path.rsplit_once(" -> ").map(|(_, dst)| dst).unwrap_or(raw_path);
            let p = unquote_git_path(effective);
            if !p.is_empty() && !paths.contains(&p) { paths.push(p); }
        }
    }

    paths
}

async fn run_git_bounded_stdout(cwd: &Path, args: &[&str], max_bytes: usize) -> LokiroResult<(String, bool)> {
    let args_desc = args.join(" ");
    let mut cmd = tokio::process::Command::new(resolve_git_binary());
    cmd.args(args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| { LokiroError::Runtime(format!("failed to execute git {args_desc}: {err}")) })?;

    let mut stdout = child.stdout.take().ok_or_else(|| { LokiroError::Runtime(format!("failed to capture git stdout for {args_desc}")) })?;
    let mut stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut captured = Vec::new();
        if let Some(ref mut err_pipe) = stderr {
            let mut chunk = [0u8; 1024];
            loop {
                match err_pipe.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let room = MAX_BOUNDED_STDERR_BYTES.saturating_sub(captured.len());
                        if room > 0 { captured.extend_from_slice(&chunk[..n.min(room)]); }
                    }
                }
            }
        }
        captured
    });

    let read_cap = max_bytes.saturating_add(4);
    let mut buf = Vec::with_capacity(read_cap.min(16 * 1024));
    let mut chunk = [0u8; 4096];
    let mut exceeded = false;

    loop {
        let n = stdout.read(&mut chunk).await.map_err(|err| { LokiroError::Runtime(format!("failed to read git stdout for {args_desc}: {err}")) })?;
        if n == 0 { break; }
        let remaining = read_cap.saturating_sub(buf.len());
        if n >= remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            if buf.len() > max_bytes || n > remaining { exceeded = true; break; }
        } else {
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > max_bytes { exceeded = true; break; }
        }
    }

    drop(stdout);

    if exceeded {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = stderr_task.await;
        let text = decode_potentially_cut_utf8(&buf);
        return Ok((text, true));
    }

    let status = child.wait().await.map_err(|err| { LokiroError::Runtime(format!("failed to wait for git {args_desc}: {err}")) })?;
    let stderr_bytes = stderr_task.await.unwrap_or_default();

    if !status.success() {
        let stderr_str = String::from_utf8_lossy(&stderr_bytes);
        let stdout_str = String::from_utf8_lossy(&buf);
        return Err(LokiroError::Runtime(format!("git {args_desc} failed (status {:?}): {} {}", status.code(), stdout_str.trim(), stderr_str.trim())));
    }

    Ok((String::from_utf8_lossy(&buf).into_owned(), false))
}

fn decode_potentially_cut_utf8(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(valid) => valid.to_string(),
        Err(err) if err.error_len().is_none() => {
            // Incomplete multi-byte UTF-8 sequence at the bounded cut point.
            String::from_utf8_lossy(&bytes[..err.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

async fn resolve_git_dir(worktree_or_repo: &Path) -> Option<PathBuf> {
    let dot_git = worktree_or_repo.join(".git");
    let meta = tokio::fs::metadata(&dot_git).await.ok()?;
    if meta.is_dir() { return Some(dot_git); }
    if meta.is_file() {
        let content = tokio::fs::read_to_string(&dot_git).await.ok()?;
        for line in content.lines() {
            if let Some(raw_dir) = line.trim().strip_prefix("gitdir:") {
                let raw_path = PathBuf::from(raw_dir.trim());
                let resolved = if raw_path.is_absolute() { raw_path } else { worktree_or_repo.join(raw_path) };
                return Some(resolved);
            }
        }
    }
    None
}

async fn has_merge_in_progress(worktree_or_repo: &Path) -> Option<bool> {
    let git_dir = resolve_git_dir(worktree_or_repo).await?;
    Some(tokio::fs::try_exists(git_dir.join("MERGE_HEAD")) .await.unwrap_or(false))
}

async fn abort_merge_if_in_progress(worktree_or_repo: &Path) {
    if matches!(has_merge_in_progress(worktree_or_repo).await, Some(false)) { return; }
    let _ = exec_git(worktree_or_repo, &["merge", "--abort"]).await;
}

async fn file_has_conflict_markers(full_path: &Path) -> bool {
    let Ok(file) = tokio::fs::File::open(full_path).await else { return false; };
    let mut reader = tokio::io::BufReader::new(file);
    let mut prefix = [0u8; 7];
    let mut prefix_len: usize = 0;
    let mut skip_to_eol = false;

    loop {
        let Ok(buf) = reader.fill_buf().await else { return false; };
        if buf.is_empty() { return false; }
        let consumed = buf.len();
        for &b in buf {
            if b == b'\n' { prefix_len = 0; skip_to_eol = false; continue; }
            if skip_to_eol { continue; }
            prefix[prefix_len] = b;
            prefix_len += 1;
            if prefix_len == 7 { if &prefix == b"<<<<<<<" || &prefix == b"=======" || &prefix == b">>>>>>>" { return true; } skip_to_eol = true; }
        }
        reader.consume(consumed);
    }
}

fn is_git_commit_sha(line: &str) -> bool { (line.len() == 40 || line.len() == 64) && line.bytes().all(|b| b.is_ascii_hexdigit()) }

async fn list_target_commits_for_paths(cwd: &Path, merge_base_sha: Option<&str>, target_head_sha: Option<&str>, paths: &[String]) -> HashMap<String, Vec<String>> {
    let mut by_path: HashMap<String, Vec<String>> = HashMap::with_capacity(paths.len());
    if paths.is_empty() { return by_path; }

    let use_range = matches!((merge_base_sha, target_head_sha), (Some(b), Some(h)) if b != h);

    // Batch paths into single `git log` calls (chunked only to avoid OS command-line length limits).
    for chunk in paths.chunks(64) {
        let requested_set: HashSet<&str> = chunk.iter().map(String::as_str).collect();
        let mut args = vec!["-c".to_string(), "core.quotepath=false".to_string(), "log".to_string(), "--format=%H".to_string(), "--name-only".to_string()];
        if use_range {
            if let (Some(base), Some(head)) = (merge_base_sha, target_head_sha) { args.push(format!("{base}..{head}")); }
        } else {
            args.push("-n".to_string());
            args.push((chunk.len().saturating_mul(5)).clamp(5, 64).to_string());
        }
        args.push("--".to_string());
        args.extend(chunk.iter().cloned());

        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let Ok(out) = exec_git(cwd, &refs).await else { continue; };
        if !out.status.success() { continue; }

        let mut current_sha: Option<String> = None;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() { continue; }
            if is_git_commit_sha(trimmed) && !requested_set.contains(trimmed) { current_sha = Some(trimmed.to_string()); continue; }
            if let Some(ref sha) = current_sha {
                let path = unquote_git_path(trimmed);
                if requested_set.contains(path.as_str()) {
                    let entry = by_path.entry(path).or_default();
                    if !use_range && entry.len() >= 5 { continue; }
                    if !entry.contains(sha) { entry.push(sha.clone()); }
                }
            }
        }
    }

    by_path
}

async fn read_bounded_line(reader: &mut tokio::io::BufReader<tokio::fs::File>, max_line_bytes: usize) -> std::io::Result<Option<String>> {
    let mut raw = Vec::new();
    let mut saw_any = false;

    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() { if !saw_any { return Ok(None); } break; }
        saw_any = true;
        if let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
            let line_part = &buf[..nl_pos];
            let room = max_line_bytes.saturating_sub(raw.len());
            if room > 0 { raw.extend_from_slice(&line_part[..line_part.len().min(room)]); }
            reader.consume(nl_pos + 1);
            break;
        } else {
            let room = max_line_bytes.saturating_sub(raw.len());
            if room > 0 { raw.extend_from_slice(&buf[..buf.len().min(room)]); }
            let len = buf.len();
            reader.consume(len);
        }
    }

    if raw.last() == Some(&b'\r') { raw.pop(); }

    Ok(Some(decode_potentially_cut_utf8(&raw)))
}

fn append_excerpt_chunk_bounded(output: &mut String, chunk: &str, max_bytes: usize) -> bool {
    if output.len() + chunk.len() <= max_bytes { output.push_str(chunk); return true; }

    let budget = max_bytes.saturating_sub(TRUNCATION_MARKER.len());
    if output.len() > budget {
        let mut end = budget;
        while end > 0 && !output.is_char_boundary(end) { end -= 1; }
        output.truncate(end);
    } else if output.len() < budget {
        let remaining = budget - output.len();
        let mut end = remaining.min(chunk.len());
        while end > 0 && !chunk.is_char_boundary(end) { end -= 1; }
        output.push_str(&chunk[..end]);
    }
    output.push_str(TRUNCATION_MARKER);
    false
}

async fn read_conflict_excerpt(full_path: &Path) -> String {
    let Ok(file) = tokio::fs::File::open(full_path).await else { return String::new(); };
    let mut reader = tokio::io::BufReader::new(file);

    let mut pre_context: VecDeque<(usize, String)> =
        VecDeque::with_capacity(CONFLICT_CONTEXT_LINES + 1);
    let mut output = String::new();
    let mut fallback_head = String::new();
    let mut fallback_truncated = false;
    let mut found_conflict = false;
    let mut in_conflict = false;
    let mut trailing_context: usize = 0;
    let mut last_emitted_line: usize = 0;
    let mut line_no: usize = 0;

    while let Ok(Some(line)) = read_bounded_line(&mut reader, MAX_CONFLICT_EXCERPT_LINE_BYTES).await
    {
        line_no += 1;

        if !found_conflict && !fallback_truncated {
            let fallback_line = format!("{line_no}: {line}\n");
            if fallback_head.len() + fallback_line.len() <= MAX_CONFLICT_EXCERPT_BYTES {
                fallback_head.push_str(&fallback_line);
            } else {
                append_excerpt_chunk_bounded(&mut fallback_head, &fallback_line, MAX_CONFLICT_EXCERPT_BYTES);
                fallback_truncated = true;
            }
        }

        let is_start = line.starts_with("<<<<<<<");
        let is_mid = line.starts_with("=======");
        let is_end = line.starts_with(">>>>>>>");

        if in_conflict {
            let formatted = format!("{line_no}: {line}\n");
            if !append_excerpt_chunk_bounded(&mut output, &formatted, MAX_CONFLICT_EXCERPT_BYTES) { return output; }
            last_emitted_line = line_no;
            if is_end { in_conflict = false; trailing_context = CONFLICT_CONTEXT_LINES; pre_context.clear(); }
            continue;
        }

        if is_start || is_mid || is_end {
            if !found_conflict { found_conflict = true; fallback_head.clear(); fallback_head.shrink_to_fit(); }

            let first_ctx_line = pre_context.iter().find(|(ln, _)| *ln > last_emitted_line).map(|(ln, _)| *ln).unwrap_or(line_no);
            if !output.is_empty() && last_emitted_line > 0 && first_ctx_line > last_emitted_line + 1
                && !append_excerpt_chunk_bounded(&mut output, "...\n", MAX_CONFLICT_EXCERPT_BYTES)
            { return output; }

            while let Some((ctx_no, ctx_text)) = pre_context.pop_front() {
                if ctx_no <= last_emitted_line { continue; }
                let formatted = format!("{ctx_no}: {ctx_text}\n");
                if !append_excerpt_chunk_bounded(&mut output, &formatted, MAX_CONFLICT_EXCERPT_BYTES)
                { return output; }
                last_emitted_line = ctx_no;
            }

            let formatted = format!("{line_no}: {line}\n");
            if !append_excerpt_chunk_bounded(&mut output, &formatted, MAX_CONFLICT_EXCERPT_BYTES) { return output; }
            last_emitted_line = line_no;

            if is_start { in_conflict = true; trailing_context = 0; } else { trailing_context = CONFLICT_CONTEXT_LINES; }
            continue;
        }

        if trailing_context > 0 {
            let formatted = format!("{line_no}: {line}\n");
            if !append_excerpt_chunk_bounded(&mut output, &formatted, MAX_CONFLICT_EXCERPT_BYTES) { return output; }
            last_emitted_line = line_no;
            trailing_context -= 1;
            continue;
        }

        if pre_context.len() == CONFLICT_CONTEXT_LINES { pre_context.pop_front(); }
        pre_context.push_back((line_no, line));
    }

    if found_conflict { output } else { fallback_head }
}

fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        trimmed[1..trimmed.len() - 1].to_string()
    } else { trimmed.to_string() }
}

async fn render_untracked_patch(full_path: &Path, rel_path: &str, max_bytes: usize) -> (String, bool) {
    let Ok(file) = tokio::fs::File::open(full_path).await else { return (String::new(), false); };

    let read_cap = max_bytes.saturating_add(4);
    let mut buf = Vec::with_capacity(read_cap.min(16 * 1024));
    let mut limited = file.take(read_cap as u64 + 1);
    if limited.read_to_end(&mut buf).await.is_err() { return (String::new(), false); }

    let read_truncated = buf.len() > read_cap;
    if read_truncated { buf.truncate(read_cap); }

    let text_opt = match std::str::from_utf8(&buf) { Ok(s) => Some(s), Err(err) if read_truncated && err.error_len().is_none() => { std::str::from_utf8(&buf[..err.valid_up_to()]).ok() } Err(_) => None };

    match text_opt {
        Some(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let count = lines.len();
            let mut out = format!("diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{count} @@\n");
            let mut cut_short = read_truncated;
            let emit_cap = max_bytes.saturating_add(4);
            for line in lines { if out.len() > emit_cap { cut_short = true; break; } out.push('+'); out.push_str(line); out.push('\n'); }
            if out.len() > max_bytes { cut_short = true; }
            (out, cut_short)
        }
        None => {
            let msg = format!("diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\nBinary file {rel_path} added\n");
            let cut_short = msg.len() > max_bytes;
            (msg, cut_short)
        }
    }
}

fn truncate_utf8_with_marker_forced(input: &str, max_bytes: usize, force_truncate: bool) -> (String, bool) {
    if !force_truncate && input.len() <= max_bytes { return (input.to_string(), false); }

    let budget = max_bytes.saturating_sub(TRUNCATION_MARKER.len());
    let mut end = budget.min(input.len());
    while end > 0 && !input.is_char_boundary(end) { end -= 1; }
    let mut out = input[..end].to_string();
    out.push_str(TRUNCATION_MARKER);
    (out, true)
}
