//! Isolated Git worktree provisioning, diff capture, merge, and cross-platform cleanup.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use lokiro_core::{LokiroError, LokiroResult};

/// Default maximum patch size captured by [`WorktreeManager::capture_diff_summary`] (64 KiB).
pub const DEFAULT_MAX_PATCH_BYTES: usize = 64 * 1024;

/// Default maximum conflict excerpt size captured per conflicted file (8 KiB).
const MAX_CONFLICT_EXCERPT_BYTES: usize = 8 * 1024;

/// Metadata describing an active isolated Git worktree for a workflow task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub base_ref: String,
}

/// Captured diff summary and bounded patch text from a task worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSummary {
    pub changed_files: Vec<String>,
    pub stat: String,
    pub patch: String,
    pub truncated: bool,
}

/// Details for a single conflicted file encountered while merging a worktree branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConflictedFileInfo {
    pub path: String,
    pub target_commits: Vec<String>,
    pub conflict_excerpt: String,
}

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
pub enum MergeWorktreeOutcome {
    Merged {
        merge_sha: String,
        merged_files: Vec<String>,
        branch_head_sha: Option<String>,
    },
    Conflict(MergeConflictDetails),
}

/// Manages `.lokiro/worktrees/<run_short>/<task_short>` worktrees using `tokio::process::Command("git")`.
#[derive(Debug, Clone)]
pub struct WorktreeManager {
    max_patch_bytes: usize,
}

impl Default for WorktreeManager {
    fn default() -> Self {
        Self {
            max_patch_bytes: DEFAULT_MAX_PATCH_BYTES,
        }
    }
}

impl WorktreeManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_patch_bytes(max_patch_bytes: usize) -> Self {
        Self { max_patch_bytes }
    }

    /// Creates an isolated Git worktree at `<repo_root>/.lokiro/worktrees/<run_short>/<task_short>`
    /// checked out on a new branch `lokiro/<run_short>/<task_short>`.
    pub async fn create_worktree(
        &self,
        repo_root: &Path,
        run_id: &str,
        task_id: &str,
        base_ref: Option<&str>,
    ) -> LokiroResult<WorktreeInfo> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let run_short = short_id(run_id);
        let task_short = short_id(task_id);

        let worktree_path = clean_root
            .join(".lokiro")
            .join("worktrees")
            .join(&run_short)
            .join(&task_short);
        let branch = format!("lokiro/{run_short}/{task_short}");

        if let Some(parent) = worktree_path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|err| {
                LokiroError::Runtime(format!(
                    "failed to create worktree parent directory {}: {err}",
                    parent.display()
                ))
            })?;
        }

        let resolved_base = match base_ref {
            Some(r) if !r.trim().is_empty() => r.trim().to_string(),
            _ => "HEAD".to_string(),
        };

        let worktree_str = path_for_git(&worktree_path)?;
        run_git(
            &clean_root,
            &["worktree", "add", "-b", &branch, &worktree_str, &resolved_base],
        )
        .await?;

        Ok(WorktreeInfo {
            repo_root: clean_root,
            worktree_path,
            branch,
            base_ref: resolved_base,
        })
    }

    /// Captures changed files, `git diff --stat`, and a bounded unified patch from `worktree_path`.
    ///
    /// Includes both tracked modifications (staged or unstaged against `HEAD`) and newly added
    /// untracked files without mutating the Git index.
    pub async fn capture_diff_summary(&self, worktree_path: &Path) -> LokiroResult<DiffSummary> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);

        let has_head = git_succeeds(&clean_wt, &["rev-parse", "--verify", "HEAD"]).await;

        let status_out = run_git(
            &clean_wt,
            &[
                "-c",
                "core.fscache=false",
                "-c",
                "core.quotepath=false",
                "status",
                "--porcelain",
                "-uall",
            ],
        )
        .await?;
        let status_text = String::from_utf8_lossy(&status_out.stdout);

        let mut changed_files = Vec::new();
        let mut untracked_files = Vec::new();
        for line in status_text.lines() {
            if line.len() < 4 {
                continue;
            }
            let code = &line[..2];
            let raw_path = line[3..].trim();
            let path = if let Some((_, new_path)) = raw_path.split_once(" -> ") {
                unquote_git_path(new_path)
            } else {
                unquote_git_path(raw_path)
            };
            if !changed_files.contains(&path) {
                changed_files.push(path.clone());
            }
            if code == "??" && !untracked_files.contains(&path) {
                untracked_files.push(path);
            }
        }

        // Belt-and-suspenders on Windows where `git status` can occasionally skip rapid writes:
        // cross-check tracked diffs and untracked files directly.
        let tracked_args: &[&str] = if has_head {
            &[
                "-c",
                "core.fscache=false",
                "-c",
                "core.quotepath=false",
                "diff",
                "HEAD",
                "--name-only",
            ]
        } else {
            &[
                "-c",
                "core.fscache=false",
                "-c",
                "core.quotepath=false",
                "diff",
                "--name-only",
            ]
        };
        if let Ok(tracked_out) = run_git(&clean_wt, tracked_args).await {
            for line in String::from_utf8_lossy(&tracked_out.stdout).lines() {
                let p = unquote_git_path(line);
                if !p.is_empty() && !changed_files.contains(&p) {
                    changed_files.push(p);
                }
            }
        }
        if let Ok(other_out) = run_git(
            &clean_wt,
            &[
                "-c",
                "core.fscache=false",
                "-c",
                "core.quotepath=false",
                "ls-files",
                "--others",
                "--exclude-standard",
            ],
        )
        .await
        {
            for line in String::from_utf8_lossy(&other_out.stdout).lines() {
                let p = unquote_git_path(line);
                if !p.is_empty() {
                    if !changed_files.contains(&p) {
                        changed_files.push(p.clone());
                    }
                    if !untracked_files.contains(&p) {
                        untracked_files.push(p);
                    }
                }
            }
        }

        let has_tracked_changes = changed_files
            .iter()
            .any(|p| !untracked_files.contains(p));

        let mut stat = if has_tracked_changes {
            let stat_args: &[&str] = if has_head {
                &[
                    "-c",
                    "core.fscache=false",
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "HEAD",
                    "--stat",
                ]
            } else {
                &[
                    "-c",
                    "core.fscache=false",
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "--stat",
                ]
            };
            let stat_out = run_git(&clean_wt, stat_args).await?;
            String::from_utf8_lossy(&stat_out.stdout)
                .trim_end()
                .to_string()
        } else {
            String::new()
        };

        if !untracked_files.is_empty() {
            if !stat.is_empty() {
                stat.push('\n');
            }
            for uf in &untracked_files {
                stat.push_str(&format!(" {uf} | (new untracked file)\n"));
            }
            stat = stat.trim_end().to_string();
        }

        let mut patch = if has_tracked_changes {
            let diff_args: &[&str] = if has_head {
                &[
                    "-c",
                    "core.fscache=false",
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "HEAD",
                ]
            } else {
                &[
                    "-c",
                    "core.fscache=false",
                    "-c",
                    "core.quotepath=false",
                    "diff",
                ]
            };
            let diff_out = run_git(&clean_wt, diff_args).await?;
            String::from_utf8_lossy(&diff_out.stdout).into_owned()
        } else {
            String::new()
        };

        for uf in &untracked_files {
            if patch.len() >= self.max_patch_bytes {
                break;
            }
            let file_path = clean_wt.join(uf);
            let synthetic = render_untracked_patch(&file_path, uf).await;
            if !synthetic.is_empty() {
                if !patch.is_empty() && !patch.ends_with('\n') {
                    patch.push('\n');
                }
                patch.push_str(&synthetic);
            }
        }

        let (bounded_patch, truncated) = truncate_utf8_with_marker(&patch, self.max_patch_bytes);

        Ok(DiffSummary {
            changed_files,
            stat,
            patch: bounded_patch,
            truncated,
        })
    }

    /// Stages and commits all pending changes in `worktree_path`. Returns `None` if working tree is clean.
    pub async fn commit_worktree_changes(
        &self,
        worktree_path: &Path,
        message: &str,
    ) -> LokiroResult<Option<String>> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let status_out = run_git(
            &clean_wt,
            &[
                "-c",
                "core.fscache=false",
                "-c",
                "core.quotepath=false",
                "status",
                "--porcelain",
                "-uall",
            ],
        )
        .await?;
        let has_status_changes = !String::from_utf8_lossy(&status_out.stdout).trim().is_empty();
        if !has_status_changes {
            let has_tracked_diff = !git_succeeds(&clean_wt, &["diff", "--quiet", "HEAD"]).await;
            let has_untracked = !has_tracked_diff
                && run_git(
                    &clean_wt,
                    &[
                        "-c",
                        "core.fscache=false",
                        "-c",
                        "core.quotepath=false",
                        "ls-files",
                        "--others",
                        "--exclude-standard",
                    ],
                )
                .await
                .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
                .unwrap_or(false);

            if !has_tracked_diff && !has_untracked {
                return Ok(None);
            }
        }

        run_git(&clean_wt, &["add", "-A"]).await?;
        run_git(&clean_wt, &["commit", "-m", message]).await?;
        let sha = run_git_non_empty_stdout(&clean_wt, &["rev-parse", "--verify", "HEAD"]).await?;
        Ok(Some(sha))
    }

    /// Returns workspace-relative paths with uncommitted modifications or untracked files in
    /// `repo_root` (excluding `.lokiro/`). Returns empty if not a Git repo or working tree is clean.
    pub async fn list_dirty_paths(&self, repo_root: &Path) -> Vec<String> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        if !clean_root.join(".git").exists() {
            return Vec::new();
        }
        let mut dirty = Vec::new();
        let mut push_path = |raw: &str| {
            let path = unquote_git_path(raw);
            if !path.is_empty()
                && !path.starts_with(".lokiro/")
                && path != ".lokiro"
                && !dirty.contains(&path)
            {
                dirty.push(path);
            }
        };

        if let Ok(out) = exec_git(
            &clean_root,
            &[
                "-c",
                "core.fscache=false",
                "-c",
                "core.quotepath=false",
                "status",
                "--porcelain",
                "-uall",
            ],
        )
        .await
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if line.len() < 4 {
                    continue;
                }
                let raw_path = line[3..].trim();
                let candidate = raw_path
                    .split_once(" -> ")
                    .map(|(_, new_path)| new_path)
                    .unwrap_or(raw_path);
                push_path(candidate);
            }
        }

        // Cross-check tracked diffs and untracked files directly (guards against Windows rapid-write stat cache).
        if let Ok(out) = exec_git(
            &clean_root,
            &[
                "-c",
                "core.fscache=false",
                "-c",
                "core.quotepath=false",
                "diff",
                "HEAD",
                "--name-only",
            ],
        )
        .await
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                push_path(line);
            }
        }

        if let Ok(out) = exec_git(
            &clean_root,
            &[
                "-c",
                "core.fscache=false",
                "-c",
                "core.quotepath=false",
                "ls-files",
                "--others",
                "--exclude-standard",
            ],
        )
        .await
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                push_path(line);
            }
        }

        dirty
    }

    /// Returns `true` if `branch` has at least one commit ahead of `target_branch`.
    pub async fn has_commits_ahead(
        &self,
        repo_root: &Path,
        branch: &str,
        target_branch: &str,
    ) -> bool {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let rev_range = format!("{target_branch}..{branch}");
        match run_git_non_empty_stdout(&clean_root, &["rev-list", "--count", &rev_range]).await {
            Ok(text) => text.parse::<u64>().unwrap_or(0) > 0,
            Err(_) => false,
        }
    }

    /// Merges `branch` into `target_branch` in `repo_root` and returns either the resulting commit
    /// metadata or structured [`MergeConflictDetails`] while keeping `repo_root` clean on conflict.
    pub async fn merge_worktree_to_base_detailed(
        &self,
        repo_root: &Path,
        branch: &str,
        target_branch: &str,
    ) -> LokiroResult<MergeWorktreeOutcome> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let current_branch = if let Ok(head_raw) =
            std::fs::read_to_string(clean_root.join(".git").join("HEAD"))
            && let Some(ref_part) = head_raw.trim().strip_prefix("ref:")
            && let Some(branch_name) = ref_part.trim().strip_prefix("refs/heads/")
            && !branch_name.is_empty()
        {
            branch_name.to_string()
        } else {
            run_git_non_empty_stdout(&clean_root, &["rev-parse", "--abbrev-ref", "HEAD"]).await?
        };

        if current_branch != target_branch {
            run_git(&clean_root, &["checkout", target_branch]).await?;
        }

        let (target_head_sha, branch_head_sha) = match exec_git(
            &clean_root,
            &["rev-parse", "--verify", "HEAD", branch],
        )
        .await
        {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                let mut lines = text
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                (lines.next(), lines.next())
            }
            _ => (
                run_git_optional_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"]).await,
                run_git_optional_stdout(&clean_root, &["rev-parse", "--verify", branch]).await,
            ),
        };
        let merge_base_sha =
            run_git_optional_stdout(&clean_root, &["merge-base", "HEAD", branch]).await;

        let merge_msg = format!("Merge lokiro worktree branch {branch}");
        let merge_res = exec_git(
            &clean_root,
            &["merge", "--no-ff", branch, "-m", &merge_msg],
        )
        .await?;

        if !merge_res.status.success() {
            let unmerged_paths = list_unmerged_paths(&clean_root).await;
            let stderr = String::from_utf8_lossy(&merge_res.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&merge_res.stdout).trim().to_string();
            let raw_output = [stdout.as_str(), stderr.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");

            if unmerged_paths.is_empty() {
                let _ = exec_git(&clean_root, &["merge", "--abort"]).await;
                return Err(LokiroError::Conflict(format!(
                    "merge conflict merging '{branch}' into '{target_branch}': {raw_output}"
                )));
            }

            let mut conflicted_files = Vec::with_capacity(unmerged_paths.len());
            for path in unmerged_paths {
                let conflict_excerpt = read_conflict_excerpt(&clean_root.join(&path)).await;
                let target_commits = list_target_commits_for_path(
                    &clean_root,
                    merge_base_sha.as_deref(),
                    target_head_sha.as_deref(),
                    &path,
                )
                .await;
                conflicted_files.push(ConflictedFileInfo {
                    path,
                    target_commits,
                    conflict_excerpt,
                });
            }

            // Always leave `repo_root` completely clean after extracting conflict metadata.
            let _ = exec_git(&clean_root, &["merge", "--abort"]).await;

            return Ok(MergeWorktreeOutcome::Conflict(MergeConflictDetails {
                branch: branch.to_string(),
                target_branch: target_branch.to_string(),
                merge_base_sha,
                target_head_sha,
                branch_head_sha,
                conflicted_files,
                raw_output,
            }));
        }

        let merge_sha = run_git_non_empty_stdout(&clean_root, &["rev-parse", "--verify", "HEAD"])
            .await
            .map_err(|_| {
                LokiroError::Runtime(format!(
                    "git rev-parse --verify HEAD returned empty SHA after merging '{branch}' into '{target_branch}'"
                ))
            })?;

        let merged_files =
            list_merged_files(&clean_root, target_head_sha.as_deref(), &merge_sha).await;

        Ok(MergeWorktreeOutcome::Merged {
            merge_sha,
            merged_files,
            branch_head_sha,
        })
    }

    /// Merges `branch` into `target_branch` in `repo_root` and returns the resulting commit SHA.
    pub async fn merge_worktree_to_base(
        &self,
        repo_root: &Path,
        branch: &str,
        target_branch: &str,
    ) -> LokiroResult<String> {
        match self
            .merge_worktree_to_base_detailed(repo_root, branch, target_branch)
            .await?
        {
            MergeWorktreeOutcome::Merged { merge_sha, .. } => Ok(merge_sha),
            MergeWorktreeOutcome::Conflict(details) => Err(LokiroError::Conflict(format!(
                "merge conflict merging '{branch}' into '{target_branch}': {}",
                details.raw_output
            ))),
        }
    }

    /// Starts an isolated merge of `target_branch` inside `worktree_path` without committing so
    /// conflicting agents can resolve conflict markers inside the task's worktree.
    /// Returns the unmerged file paths (empty if `target_branch` merged cleanly).
    pub async fn prepare_conflict_resolution_worktree(
        &self,
        worktree_path: &Path,
        target_branch: &str,
    ) -> LokiroResult<Vec<String>> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let _ = exec_git(&clean_wt, &["merge", "--abort"]).await;
        let out = exec_git(
            &clean_wt,
            &["merge", "--no-commit", "--no-ff", target_branch],
        )
        .await?;
        let unmerged = list_unmerged_paths(&clean_wt).await;
        if !out.status.success() && unmerged.is_empty() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            return Err(LokiroError::Runtime(format!(
                "failed to prepare conflict resolution in {}: {} {}",
                clean_wt.display(),
                stdout.trim(),
                stderr.trim()
            )));
        }
        Ok(unmerged)
    }

    /// Best-effort abort of any in-progress merge inside `worktree_path`.
    pub async fn abort_worktree_merge(&self, worktree_path: &Path) -> LokiroResult<()> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let _ = exec_git(&clean_wt, &["merge", "--abort"]).await;
        Ok(())
    }

    /// Scans `paths` and any currently unmerged files inside `worktree_path` for remaining Git
    /// conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`).
    pub async fn find_remaining_conflict_markers(
        &self,
        worktree_path: &Path,
        paths: &[String],
    ) -> LokiroResult<Vec<String>> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let mut check_paths = list_unmerged_paths(&clean_wt).await;
        for p in paths {
            if !check_paths.contains(p) {
                check_paths.push(p.clone());
            }
        }

        let mut remaining = Vec::new();
        for rel in check_paths {
            let full = clean_wt.join(&rel);
            let Ok(text) = tokio::fs::read_to_string(&full).await else {
                continue;
            };
            if text.lines().any(|line| {
                line.starts_with("<<<<<<<")
                    || line.starts_with("=======")
                    || line.starts_with(">>>>>>>")
            }) {
                remaining.push(rel);
            }
        }
        Ok(remaining)
    }

    /// Stages resolved files inside `worktree_path` and commits the merge resolution, returning `HEAD` SHA.
    pub async fn commit_conflict_resolution(
        &self,
        worktree_path: &Path,
        message: &str,
    ) -> LokiroResult<String> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        run_git(&clean_wt, &["add", "-A"]).await?;

        let has_merge_head = git_succeeds(&clean_wt, &["rev-parse", "--verify", "MERGE_HEAD"]).await;
        let has_staged_diff = !git_succeeds(&clean_wt, &["diff", "--cached", "--quiet"]).await;
        if has_merge_head || has_staged_diff {
            run_git(&clean_wt, &["commit", "-m", message]).await?;
        }

        run_git_non_empty_stdout(&clean_wt, &["rev-parse", "--verify", "HEAD"]).await
    }

    /// Captures a bounded unified diff of `paths` in `worktree_path` against `target_branch`
    /// for counterparty review & sign-off.
    pub async fn capture_conflict_resolution_diff(
        &self,
        worktree_path: &Path,
        target_branch: &str,
        paths: &[String],
    ) -> LokiroResult<String> {
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let mut owned_args = vec![
            "-c".to_string(),
            "core.fscache=false".to_string(),
            "-c".to_string(),
            "core.quotepath=false".to_string(),
            "diff".to_string(),
            target_branch.to_string(),
        ];
        if !paths.is_empty() {
            owned_args.push("--".to_string());
            owned_args.extend(paths.iter().cloned());
        }
        let refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
        let out = run_git(&clean_wt, &refs).await?;
        let text = String::from_utf8_lossy(&out.stdout);
        let (bounded, _) = truncate_utf8_with_marker(&text, self.max_patch_bytes);
        Ok(bounded)
    }

    /// Removes the worktree directory (safely on Windows and Unix) and optionally deletes `branch`.
    pub async fn cleanup_worktree(
        &self,
        repo_root: &Path,
        worktree_path: &Path,
        branch: Option<&str>,
    ) -> LokiroResult<()> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let clean_wt = strip_windows_verbatim_prefix(worktree_path);
        let wt_str = path_for_git(&clean_wt)?;

        let remove_res =
            exec_git(&clean_root, &["worktree", "remove", "--force", &wt_str]).await?;

        if !remove_res.status.success() && clean_wt.exists() {
            // Windows can occasionally fail `git worktree remove` on nested directories or
            // stale locks; fall back to filesystem removal followed by `git worktree prune`.
            tokio::fs::remove_dir_all(&clean_wt).await.map_err(|err| {
                LokiroError::Runtime(format!(
                    "failed to remove worktree directory {}: {err}",
                    clean_wt.display()
                ))
            })?;
        }

        let _ = run_git(&clean_root, &["worktree", "prune"]).await;

        if let Some(branch_name) = branch {
            let exists =
                git_succeeds(&clean_root, &["show-ref", "--verify", &format!("refs/heads/{branch_name}")])
                    .await;
            if exists {
                run_git(&clean_root, &["branch", "-D", branch_name]).await?;
            }
        }

        Ok(())
    }

    /// Cleans up all worktrees created under `.lokiro/worktrees/<run_short>`.
    pub async fn cleanup_run_worktrees(
        &self,
        repo_root: &Path,
        run_id: &str,
    ) -> LokiroResult<()> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let run_short = short_id(run_id);
        let run_dir = clean_root.join(".lokiro").join("worktrees").join(&run_short);

        if !run_dir.exists() {
            return Ok(());
        }

        let mut entries = tokio::fs::read_dir(&run_dir).await.map_err(|err| {
            LokiroError::Runtime(format!("failed to read {}: {err}", run_dir.display()))
        })?;

        while let Some(entry) = entries.next_entry().await.map_err(|err| {
            LokiroError::Runtime(format!("failed to iterate {}: {err}", run_dir.display()))
        })? {
            let path = entry.path();
            if path.is_dir() {
                let task_short = entry.file_name().to_string_lossy().into_owned();
                let branch = format!("lokiro/{run_short}/{task_short}");
                self.cleanup_worktree(&clean_root, &path, Some(&branch))
                    .await?;
            }
        }

        let _ = tokio::fs::remove_dir(&run_dir).await;
        Ok(())
    }
}

/// Derives an 8-character filesystem- and git-branch-safe short identifier.
pub fn short_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(8)
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

fn path_for_git(path: &Path) -> LokiroResult<String> {
    let clean = strip_windows_verbatim_prefix(path);
    clean
        .to_str()
        .map(|s| s.replace('\\', "/"))
        .ok_or_else(|| LokiroError::Runtime(format!("non-UTF-8 path: {}", path.display())))
}

pub fn resolve_git_binary() -> &'static Path {
    static GIT_BIN: OnceLock<PathBuf> = OnceLock::new();
    GIT_BIN.get_or_init(|| {
        #[cfg(windows)]
        {
            if let Some(path_var) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&path_var) {
                    let candidate = dir.join("git.exe");
                    if !candidate.is_file() {
                        continue;
                    }
                    // Git for Windows' `cmd/git.exe` wrapper can intermittently flush empty stdout
                    // on exit 0; prefer the underlying `mingw64/bin/git.exe` when available.
                    if dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("cmd"))
                        && let Some(git_root) = dir.parent()
                    {
                        let mingw_git = git_root.join("mingw64").join("bin").join("git.exe");
                        if mingw_git.is_file() {
                            return mingw_git;
                        }
                    }
                    return candidate;
                }
            }
        }
        PathBuf::from("git")
    })
}

async fn exec_git(cwd: &Path, args: &[&str]) -> LokiroResult<std::process::Output> {
    let cwd_owned = cwd.to_path_buf();
    let args_owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let args_desc = args_owned.join(" ");
    let git_bin = resolve_git_binary();

    tokio::task::spawn_blocking(move || {
        std::process::Command::new(git_bin)
            .args(&args_owned)
            .current_dir(&cwd_owned)
            .output()
    })
    .await
    .map_err(|err| LokiroError::Runtime(format!("git task join failed for {args_desc}: {err}")))?
    .map_err(|err| LokiroError::Runtime(format!("failed to execute git {args_desc}: {err}")))
}

async fn run_git(cwd: &Path, args: &[&str]) -> LokiroResult<std::process::Output> {
    let output = exec_git(cwd, args).await?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(LokiroError::Runtime(format!(
            "git {} failed (status {:?}): {} {}",
            args.join(" "),
            output.status.code(),
            stdout.trim(),
            stderr.trim()
        )));
    }

    Ok(output)
}

async fn run_git_non_empty_stdout(cwd: &Path, args: &[&str]) -> LokiroResult<String> {
    // Git for Windows wrapper (`cmd/git.exe`) can intermittently flush an empty stdout with exit 0;
    // retry commands that are guaranteed to return non-empty output (e.g. `rev-parse`, `rev-list --count`).
    for _ in 0..4 {
        let output = run_git(cwd, args).await?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !text.is_empty() {
            return Ok(text);
        }
    }
    Err(LokiroError::Runtime(format!(
        "git {} returned empty stdout after retries",
        args.join(" ")
    )))
}

async fn git_succeeds(cwd: &Path, args: &[&str]) -> bool {
    exec_git(cwd, args)
        .await
        .map(|out| out.status.success())
        .unwrap_or(false)
}

async fn run_git_optional_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = exec_git(cwd, args).await.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

async fn list_unmerged_paths(cwd: &Path) -> Vec<String> {
    let Ok(out) = exec_git(
        cwd,
        &[
            "-c",
            "core.fscache=false",
            "-c",
            "core.quotepath=false",
            "diff",
            "--name-only",
            "--diff-filter=U",
        ],
    )
    .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let p = unquote_git_path(line);
        if !p.is_empty() && !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths
}

async fn list_merged_files(
    cwd: &Path,
    target_head_sha: Option<&str>,
    merge_sha: &str,
) -> Vec<String> {
    let args: Vec<String> = if let Some(base) = target_head_sha {
        vec![
            "-c".into(),
            "core.quotepath=false".into(),
            "diff".into(),
            "--name-only".into(),
            format!("{base}..{merge_sha}"),
        ]
    } else {
        vec![
            "-c".into(),
            "core.quotepath=false".into(),
            "diff-tree".into(),
            "--no-commit-id".into(),
            "--name-only".into(),
            "-r".into(),
            merge_sha.into(),
        ]
    };
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let Ok(out) = exec_git(cwd, &refs).await else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(unquote_git_path)
        .filter(|p| !p.is_empty())
        .collect()
}

async fn list_target_commits_for_path(
    cwd: &Path,
    merge_base_sha: Option<&str>,
    target_head_sha: Option<&str>,
    path: &str,
) -> Vec<String> {
    let mut args = vec!["log".to_string(), "--format=%H".to_string()];
    match (merge_base_sha, target_head_sha) {
        (Some(base), Some(head)) if base != head => args.push(format!("{base}..{head}")),
        _ => {
            args.push("-n".to_string());
            args.push("5".to_string());
        }
    }
    args.push("--".to_string());
    args.push(path.to_string());

    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let Ok(out) = exec_git(cwd, &refs).await else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

async fn read_conflict_excerpt(full_path: &Path) -> String {
    let Ok(bytes) = tokio::fs::read(full_path).await else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let (bounded, _) = truncate_utf8_with_marker(&text, MAX_CONFLICT_EXCERPT_BYTES);
    bounded
}

fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

async fn render_untracked_patch(full_path: &Path, rel_path: &str) -> String {
    let Ok(bytes) = tokio::fs::read(full_path).await else {
        return String::new();
    };

    match String::from_utf8(bytes) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let count = lines.len();
            let mut out = format!(
                "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{count} @@\n"
            );
            for line in lines {
                out.push('+');
                out.push_str(line);
                out.push('\n');
            }
            out
        }
        Err(_) => format!(
            "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\nBinary file {rel_path} added\n"
        ),
    }
}

fn truncate_utf8_with_marker(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }

    let marker = "\n... [truncated]";
    let budget = max_bytes.saturating_sub(marker.len());
    let mut end = budget.min(input.len());
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = input[..end].to_string();
    out.push_str(marker);
    (out, true)
}
