//! Isolated Git worktree provisioning, diff capture, merge, and cross-platform cleanup.

use std::path::{Path, PathBuf};

use lokiro_core::{LokiroError, LokiroResult};

/// Default maximum patch size captured by [`WorktreeManager::capture_diff_summary`] (64 KiB).
pub const DEFAULT_MAX_PATCH_BYTES: usize = 64 * 1024;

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
            &["-c", "core.fscache=false", "status", "--porcelain", "-uall"],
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
            &["-c", "core.fscache=false", "diff", "HEAD", "--name-only"]
        } else {
            &["-c", "core.fscache=false", "diff", "--name-only"]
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

        let stat_args: &[&str] = if has_head {
            &["diff", "HEAD", "--stat"]
        } else {
            &["diff", "--stat"]
        };
        let stat_out = run_git(&clean_wt, stat_args).await?;
        let mut stat = String::from_utf8_lossy(&stat_out.stdout).trim_end().to_string();

        if !untracked_files.is_empty() {
            if !stat.is_empty() {
                stat.push('\n');
            }
            for uf in &untracked_files {
                stat.push_str(&format!(" {uf} | (new untracked file)\n"));
            }
            stat = stat.trim_end().to_string();
        }

        let diff_args: &[&str] = if has_head {
            &["diff", "HEAD"]
        } else {
            &["diff"]
        };
        let diff_out = run_git(&clean_wt, diff_args).await?;
        let mut patch = String::from_utf8_lossy(&diff_out.stdout).into_owned();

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
            &["-c", "core.fscache=false", "status", "--porcelain", "-uall"],
        )
        .await?;
        let has_status_changes = !String::from_utf8_lossy(&status_out.stdout).trim().is_empty();
        let has_tracked_diff = !git_succeeds(&clean_wt, &["diff", "--quiet", "HEAD"]).await;
        let has_untracked = run_git(
            &clean_wt,
            &[
                "-c",
                "core.fscache=false",
                "ls-files",
                "--others",
                "--exclude-standard",
            ],
        )
        .await
        .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false);

        if !has_status_changes && !has_tracked_diff && !has_untracked {
            return Ok(None);
        }

        run_git(&clean_wt, &["add", "-A"]).await?;
        run_git(&clean_wt, &["commit", "-m", message]).await?;
        let rev = run_git(&clean_wt, &["rev-parse", "HEAD"]).await?;
        Ok(Some(
            String::from_utf8_lossy(&rev.stdout).trim().to_string(),
        ))
    }

    /// Merges `branch` into `target_branch` in `repo_root` and returns the resulting commit SHA.
    pub async fn merge_worktree_to_base(
        &self,
        repo_root: &Path,
        branch: &str,
        target_branch: &str,
    ) -> LokiroResult<String> {
        let clean_root = strip_windows_verbatim_prefix(repo_root);
        let current_out = run_git(&clean_root, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
        let current_branch = String::from_utf8_lossy(&current_out.stdout).trim().to_string();

        if current_branch != target_branch {
            run_git(&clean_root, &["checkout", target_branch]).await?;
        }

        let merge_msg = format!("Merge lokiro worktree branch {branch}");
        let merge_res = exec_git(
            &clean_root,
            &["merge", "--no-ff", branch, "-m", &merge_msg],
        )
        .await?;

        if !merge_res.status.success() {
            // Abort dirty merge state cleanly before returning conflict error.
            let _ = exec_git(&clean_root, &["merge", "--abort"]).await;
            let stderr = String::from_utf8_lossy(&merge_res.stderr);
            let stdout = String::from_utf8_lossy(&merge_res.stdout);
            return Err(LokiroError::Conflict(format!(
                "merge conflict merging '{branch}' into '{target_branch}': {stdout} {stderr}"
            )));
        }

        for _ in 0..2 {
            let rev_out = run_git(&clean_root, &["rev-parse", "--verify", "HEAD"]).await?;
            let sha = String::from_utf8_lossy(&rev_out.stdout).trim().to_string();
            if !sha.is_empty() {
                return Ok(sha);
            }
        }

        Err(LokiroError::Runtime(format!(
            "git rev-parse --verify HEAD returned empty SHA after merging '{branch}' into '{target_branch}'"
        )))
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

async fn exec_git(cwd: &Path, args: &[&str]) -> LokiroResult<std::process::Output> {
    let cwd_owned = cwd.to_path_buf();
    let args_owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let args_desc = args_owned.join(" ");

    tokio::task::spawn_blocking(move || {
        std::process::Command::new("git")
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

async fn git_succeeds(cwd: &Path, args: &[&str]) -> bool {
    exec_git(cwd, args)
        .await
        .map(|out| out.status.success())
        .unwrap_or(false)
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
