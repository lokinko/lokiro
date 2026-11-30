//! Glob-based file lease conflict detection, scope containment, and TTL management.

use std::collections::HashMap;
use std::sync::RwLock;

use chrono::{DateTime, Duration, Utc};
use globset::{Glob, GlobSetBuilder};
use uuid::Uuid;

use lokiro_core::{FileLease, IsolationMode, LokiroError, LokiroResult, TaskNode};

/// Default file lease TTL in seconds (5 minutes).
pub const DEFAULT_LEASE_TTL_SECONDS: u64 = 300;

/// Maximum allowed file lease TTL in seconds (1 hour).
pub const MAX_LEASE_TTL_SECONDS: u64 = 3600;

/// Evaluates path/glob normalization, overlap detection, scope containment, and lease TTLs.
#[derive(Debug, Default, Clone, Copy)]
pub struct LeaseEvaluator;

impl LeaseEvaluator {
    /// Normalizes a path or glob pattern for cross-platform comparison.
    ///
    /// - Converts `\` to `/`
    /// - Strips leading `./`
    /// - Collapses duplicate `/`
    /// - Converts trailing `/` (directory notation) into `/**`
    /// - Rejects empty strings, absolute paths, UNC paths, Windows drive letters, and `..` segments
    pub fn normalize_glob(raw: &str) -> LokiroResult<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(LokiroError::PolicyViolation(
                "glob pattern cannot be empty".to_string(),
            ));
        }

        let slashed = trimmed.replace('\\', "/");

        if slashed.starts_with('/') {
            return Err(LokiroError::PolicyViolation(format!(
                "absolute path not allowed in lease glob: {raw}"
            )));
        }

        let bytes = slashed.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Err(LokiroError::PolicyViolation(format!(
                "drive-qualified path not allowed in lease glob: {raw}"
            )));
        }

        let had_trailing_slash = slashed.ends_with('/');
        let mut parts: Vec<&str> = Vec::new();
        for seg in slashed.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                return Err(LokiroError::PolicyViolation(format!(
                    "parent traversal '..' not allowed in lease glob: {raw}"
                )));
            }
            parts.push(seg);
        }

        if parts.is_empty() {
            return Err(LokiroError::PolicyViolation(format!(
                "glob pattern resolves to empty relative path: {raw}"
            )));
        }

        let mut normalized = parts.join("/");
        if had_trailing_slash && parts.last() != Some(&"**") {
            normalized.push_str("/**");
        }

        Ok(normalized)
    }

    /// Returns `true` if `lease` has expired at or before `now`.
    pub fn is_expired(lease: &FileLease, now: DateTime<Utc>) -> bool {
        lease.expires_at <= now
    }

    /// Filters a slice of leases to only those belonging to `workspace_id` that are still active at `now`.
    pub fn filter_active<'a>(
        leases: &'a [FileLease],
        workspace_id: &str,
        now: DateTime<Utc>,
    ) -> Vec<&'a FileLease> {
        leases
            .iter()
            .filter(|lease| lease.workspace_id == workspace_id && !Self::is_expired(lease, now))
            .collect()
    }

    /// Returns `true` if two normalized or raw glob patterns can match any common path.
    pub fn patterns_overlap(pattern_a: &str, pattern_b: &str) -> LokiroResult<bool> {
        let norm_a = Self::normalize_glob(pattern_a)?;
        let norm_b = Self::normalize_glob(pattern_b)?;

        if Self::is_universal_glob(&norm_a) || Self::is_universal_glob(&norm_b) {
            return Ok(true);
        }

        if norm_a == norm_b {
            return Ok(true);
        }

        let expanded_a = expand_braces(&norm_a, 32);
        let expanded_b = expand_braces(&norm_b, 32);

        for ea in &expanded_a {
            for eb in &expanded_b {
                let segs_a: Vec<&str> = ea.split('/').collect();
                let segs_b: Vec<&str> = eb.split('/').collect();
                if path_segments_overlap(&segs_a, &segs_b) {
                    return Ok(true);
                }
            }
        }

        // Cross-check with globset's default (non-literal-separator) matcher on concrete probes
        // so rootless globs like `*.rs` overlap `src/main.rs` accurately.
        if globset_probe_overlap(&expanded_a, &expanded_b)? {
            return Ok(true);
        }

        Ok(false)
    }

    /// Returns `true` if any pattern in `scopes_a` overlaps any pattern in `scopes_b`.
    pub fn scopes_overlap(scopes_a: &[String], scopes_b: &[String]) -> LokiroResult<bool> {
        for pa in scopes_a {
            for pb in scopes_b {
                if Self::patterns_overlap(pa, pb)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Returns `true` if `requested` is wholly covered by at least one pattern in `allowed_scopes`.
    pub fn is_pattern_covered(requested: &str, allowed_scopes: &[String]) -> LokiroResult<bool> {
        let norm_req = Self::normalize_glob(requested)?;
        let req_expanded = expand_braces(&norm_req, 32);

        for allowed in allowed_scopes {
            let norm_allowed = Self::normalize_glob(allowed)?;
            if Self::is_universal_glob(&norm_allowed) {
                return Ok(true);
            }
            let allowed_expanded = expand_braces(&norm_allowed, 32);
            let all_parts_covered = req_expanded.iter().all(|req_variant| {
                let req_segs: Vec<&str> = req_variant.split('/').collect();
                allowed_expanded.iter().any(|sup_variant| {
                    let sup_segs: Vec<&str> = sup_variant.split('/').collect();
                    path_segments_covered_by(&req_segs, &sup_segs)
                })
            });
            if all_parts_covered {
                return Ok(true);
            }
        }

        Ok(false)
    }

    /// Validates that a lease request is permitted by the task's isolation mode and declared scopes.
    pub fn validate_task_lease_scope(
        task: &TaskNode,
        glob_pattern: &str,
        exclusive: bool,
    ) -> LokiroResult<String> {
        let normalized = Self::normalize_glob(glob_pattern)?;

        if task.isolation_mode == IsolationMode::ReadOnly && exclusive {
            return Err(LokiroError::PolicyViolation(format!(
                "task {} is ReadOnly and cannot acquire exclusive write lease on {normalized}",
                task.id
            )));
        }

        if exclusive {
            if !task.write_scope.is_empty()
                && !Self::is_pattern_covered(&normalized, &task.write_scope)?
            {
                return Err(LokiroError::PolicyViolation(format!(
                    "lease pattern '{normalized}' is outside task {} write_scope {:?}",
                    task.id, task.write_scope
                )));
            }
        } else {
            let has_scope_restriction =
                !task.read_scope.is_empty() || !task.write_scope.is_empty();
            if has_scope_restriction {
                let in_read = !task.read_scope.is_empty()
                    && Self::is_pattern_covered(&normalized, &task.read_scope)?;
                let in_write = !task.write_scope.is_empty()
                    && Self::is_pattern_covered(&normalized, &task.write_scope)?;
                if !in_read && !in_write {
                    return Err(LokiroError::PolicyViolation(format!(
                        "shared lease pattern '{normalized}' is outside task {} read/write scopes",
                        task.id
                    )));
                }
            }
        }

        Ok(normalized)
    }

    /// Finds all active leases in `leases` that conflict with a candidate lease request.
    pub fn find_conflicts<'a>(
        workspace_id: &str,
        task_id: &str,
        agent_id: &str,
        glob_pattern: &str,
        exclusive: bool,
        leases: &'a [FileLease],
        now: DateTime<Utc>,
    ) -> LokiroResult<Vec<&'a FileLease>> {
        let norm_req = Self::normalize_glob(glob_pattern)?;
        let mut conflicts = Vec::new();

        for existing in leases {
            if existing.workspace_id != workspace_id || Self::is_expired(existing, now) {
                continue;
            }
            if existing.task_id == task_id && existing.agent_id == agent_id {
                continue;
            }
            if !exclusive && !existing.exclusive {
                continue;
            }
            if Self::patterns_overlap(&norm_req, &existing.glob_pattern)? {
                conflicts.push(existing);
            }
        }

        Ok(conflicts)
    }

    fn is_universal_glob(normalized: &str) -> bool {
        matches!(normalized, "*" | "**" | "**/*")
    }
}

/// Request payload for acquiring or renewing a file lease.
#[derive(Debug, Clone)]
pub struct LeaseAcquireRequest {
    pub workspace_id: String,
    pub run_id: Option<String>,
    pub task_id: String,
    pub agent_id: String,
    pub glob_pattern: String,
    pub exclusive: bool,
    pub ttl_seconds: Option<u64>,
}

/// Thread-safe in-memory file lease registry for runtime coordination and sweeping.
#[derive(Debug, Default)]
pub struct LeaseManager {
    leases: RwLock<HashMap<String, FileLease>>,
}

impl LeaseManager {
    pub fn new() -> Self {
        Self {
            leases: RwLock::new(HashMap::new()),
        }
    }

    /// Acquires a new lease or idempotently renews an existing identical active lease.
    pub fn acquire(
        &self,
        req: LeaseAcquireRequest,
        now: DateTime<Utc>,
    ) -> LokiroResult<FileLease> {
        let normalized = LeaseEvaluator::normalize_glob(&req.glob_pattern)?;
        let ttl = clamp_ttl(req.ttl_seconds);
        let new_expires_at = now + Duration::seconds(ttl as i64);

        let mut guard = self
            .leases
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        // Prune expired entries opportunistically? Keep sweep_expired explicit, just ignore expired here.
        if let Some(existing) = guard.values_mut().find(|l| {
            l.workspace_id == req.workspace_id
                && l.task_id == req.task_id
                && l.agent_id == req.agent_id
                && l.glob_pattern == normalized
                && l.exclusive == req.exclusive
                && !LeaseEvaluator::is_expired(l, now)
        }) {
            existing.expires_at = new_expires_at;
            return Ok(existing.clone());
        }

        let snapshot: Vec<FileLease> = guard.values().cloned().collect();
        let conflicts = LeaseEvaluator::find_conflicts(
            &req.workspace_id,
            &req.task_id,
            &req.agent_id,
            &normalized,
            req.exclusive,
            &snapshot,
            now,
        )?;

        if let Some(first) = conflicts.first() {
            return Err(LokiroError::LeaseDenied(format!(
                "pattern '{}' conflicts with active {} lease '{}' held by agent '{}' on task '{}'",
                normalized,
                if first.exclusive { "exclusive" } else { "shared" },
                first.glob_pattern,
                first.agent_id,
                first.task_id
            )));
        }

        let lease = FileLease {
            id: Uuid::new_v4().to_string(),
            workspace_id: req.workspace_id,
            run_id: req.run_id,
            task_id: req.task_id,
            agent_id: req.agent_id,
            glob_pattern: normalized,
            exclusive: req.exclusive,
            acquired_at: now,
            expires_at: new_expires_at,
        };

        guard.insert(lease.id.clone(), lease.clone());
        Ok(lease)
    }

    /// Releases a lease if owned by `agent_id` in `workspace_id`.
    pub fn release(
        &self,
        workspace_id: &str,
        lease_id: &str,
        agent_id: &str,
    ) -> LokiroResult<FileLease> {
        let mut guard = self
            .leases
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        let existing = guard
            .get(lease_id)
            .ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?;

        if existing.workspace_id != workspace_id {
            return Err(LokiroError::NotFound(format!("lease {lease_id}")));
        }

        if existing.agent_id != agent_id {
            return Err(LokiroError::PolicyViolation(format!(
                "agent '{agent_id}' cannot release lease '{lease_id}' owned by '{}'",
                existing.agent_id
            )));
        }

        let removed = guard
            .remove(lease_id)
            .ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?;
        Ok(removed)
    }

    /// Renews an active lease held by `agent_id`.
    pub fn renew(
        &self,
        lease_id: &str,
        agent_id: &str,
        ttl_seconds: Option<u64>,
        now: DateTime<Utc>,
    ) -> LokiroResult<FileLease> {
        let ttl = clamp_ttl(ttl_seconds);
        let mut guard = self
            .leases
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        let lease = guard
            .get_mut(lease_id)
            .ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?;

        if lease.agent_id != agent_id {
            return Err(LokiroError::PolicyViolation(format!(
                "agent '{agent_id}' cannot renew lease '{lease_id}' owned by '{}'",
                lease.agent_id
            )));
        }

        if LeaseEvaluator::is_expired(lease, now) {
            return Err(LokiroError::LeaseDenied(format!(
                "lease '{lease_id}' already expired at {}",
                lease.expires_at
            )));
        }

        lease.expires_at = now + Duration::seconds(ttl as i64);
        Ok(lease.clone())
    }

    /// Removes and returns all leases whose TTL has expired at or before `now`.
    pub fn sweep_expired(&self, now: DateTime<Utc>) -> LokiroResult<Vec<FileLease>> {
        let mut guard = self
            .leases
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        let expired_ids: Vec<String> = guard
            .iter()
            .filter_map(|(id, lease)| {
                if LeaseEvaluator::is_expired(lease, now) {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();

        let mut expired = Vec::with_capacity(expired_ids.len());
        for id in expired_ids {
            if let Some(lease) = guard.remove(&id) {
                expired.push(lease);
            }
        }
        Ok(expired)
    }

    /// Returns all active (unexpired) leases for `workspace_id` at `now`.
    pub fn active_leases(
        &self,
        workspace_id: &str,
        now: DateTime<Utc>,
    ) -> LokiroResult<Vec<FileLease>> {
        let guard = self
            .leases
            .read()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;
        Ok(guard
            .values()
            .filter(|l| l.workspace_id == workspace_id && !LeaseEvaluator::is_expired(l, now))
            .cloned()
            .collect())
    }
}

fn clamp_ttl(ttl: Option<u64>) -> u64 {
    ttl.unwrap_or(DEFAULT_LEASE_TTL_SECONDS)
        .clamp(1, MAX_LEASE_TTL_SECONDS)
}

fn expand_braces(pattern: &str, max_variants: usize) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_string()];
    };
    let Some(rel_close) = pattern[open..].find('}') else {
        return vec![pattern.to_string()];
    };
    let close = open + rel_close;
    let prefix = &pattern[..open];
    let inner = &pattern[open + 1..close];
    let suffix = &pattern[close + 1..];

    let mut out = Vec::new();
    for choice in inner.split(',') {
        let combined = format!("{prefix}{choice}{suffix}");
        for expanded in expand_braces(&combined, max_variants) {
            out.push(expanded);
            if out.len() >= max_variants {
                return out;
            }
        }
    }
    if out.is_empty() {
        vec![pattern.to_string()]
    } else {
        out
    }
}

fn path_segments_overlap(segs_a: &[&str], segs_b: &[&str]) -> bool {
    let n = segs_a.len();
    let m = segs_b.len();
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[n][m] = true;

    for i in (0..=n).rev() {
        for j in (0..=m).rev() {
            if i == n && j == m {
                continue;
            }
            let a_is_globstar = i < n && segs_a[i] == "**";
            let b_is_globstar = j < m && segs_b[j] == "**";

            let mut res = false;
            if a_is_globstar {
                res |= dp[i + 1][j];
                if j < m {
                    res |= dp[i][j + 1];
                }
            }
            if b_is_globstar {
                res |= dp[i][j + 1];
                if i < n {
                    res |= dp[i + 1][j];
                }
            }
            if i < n && j < m && !a_is_globstar && !b_is_globstar {
                if segment_glob_overlaps(segs_a[i], segs_b[j]) {
                    res |= dp[i + 1][j + 1];
                }
            }
            dp[i][j] = res;
        }
    }

    dp[0][0]
}

fn path_segments_covered_by(sub: &[&str], sup: &[&str]) -> bool {
    let n = sub.len();
    let m = sup.len();
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[n][m] = true;

    for i in (0..=n).rev() {
        for j in (0..=m).rev() {
            if i == n && j == m {
                continue;
            }
            if j < m && sup[j] == "**" {
                let mut res = dp[i][j + 1];
                if i < n {
                    res |= dp[i + 1][j];
                }
                dp[i][j] = res;
            } else if i < n && j < m {
                if sub[i] == "**" {
                    // A recursive pattern is only covered if sup[j] is `**` (handled above).
                    dp[i][j] = false;
                } else {
                    dp[i][j] = segment_covered_by(sub[i], sup[j]) && dp[i + 1][j + 1];
                }
            }
        }
    }

    dp[0][0]
}

/// Checks whether two single-segment glob tokens can match a common filename segment.
fn segment_glob_overlaps(a: &str, b: &str) -> bool {
    if a == "*" || b == "*" || a == b {
        return true;
    }
    if a.contains('[') || b.contains('[') {
        // Conservative overlap when character classes appear inside the same segment.
        return true;
    }

    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let n = ac.len();
    let m = bc.len();
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[n][m] = true;

    for i in (0..=n).rev() {
        for j in (0..=m).rev() {
            if i == n && j == m {
                continue;
            }
            let a_star = i < n && ac[i] == '*';
            let b_star = j < m && bc[j] == '*';

            let mut res = false;
            if a_star {
                res |= dp[i + 1][j];
                if j < m {
                    res |= dp[i][j + 1];
                }
            }
            if b_star {
                res |= dp[i][j + 1];
                if i < n {
                    res |= dp[i + 1][j];
                }
            }
            if i < n && j < m && !a_star && !b_star {
                let chars_match = ac[i] == '?' || bc[j] == '?' || ac[i] == bc[j];
                if chars_match {
                    res |= dp[i + 1][j + 1];
                }
            }
            dp[i][j] = res;
        }
    }

    dp[0][0]
}

fn segment_covered_by(sub: &str, sup: &str) -> bool {
    if sup == "*" || sub == sup {
        return true;
    }
    if sub.contains('*') || sub.contains('?') || sub.contains('[') {
        // Only check exact equality or sup == "*" when sub itself has wildcards,
        // or verify sub matches sup when sub has no wildcards.
        return segment_glob_subset_simple(sub, sup);
    }
    if let Ok(glob) = Glob::new(sup) {
        return glob.compile_matcher().is_match(sub);
    }
    false
}

fn segment_glob_subset_simple(sub: &str, sup: &str) -> bool {
    // Check if prefix/suffix literal constraints of `sup` are satisfied by `sub`.
    if !sup.contains('*') && !sup.contains('?') && !sup.contains('[') {
        return sub == sup;
    }
    if let (Some(sup_prefix), Some(sup_suffix)) = (
        sup.split('*').next().filter(|_| sup.matches('*').count() == 1),
        sup.split('*').nth(1).filter(|_| sup.matches('*').count() == 1),
    ) {
        if !sup_prefix.contains('?')
            && !sup_prefix.contains('[')
            && !sup_suffix.contains('?')
            && !sup_suffix.contains('[')
        {
            return sub.starts_with(sup_prefix)
                && sub.ends_with(sup_suffix)
                && sub.len() >= sup_prefix.len() + sup_suffix.len();
        }
    }
    false
}

fn globset_probe_overlap(patterns_a: &[String], patterns_b: &[String]) -> LokiroResult<bool> {
    let set_a = build_globset(patterns_a)?;
    let set_b = build_globset(patterns_b)?;

    for pb in patterns_b {
        for probe in make_probes(pb) {
            if set_a.is_match(&probe) {
                return Ok(true);
            }
        }
    }
    for pa in patterns_a {
        for probe in make_probes(pa) {
            if set_b.is_match(&probe) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn build_globset(patterns: &[String]) -> LokiroResult<globset::GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        let glob = Glob::new(p)
            .map_err(|err| LokiroError::Validation(format!("invalid glob '{p}': {err}")))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|err| LokiroError::Validation(format!("failed to compile globset: {err}")))
}

fn make_probes(pattern: &str) -> Vec<String> {
    let segs: Vec<&str> = pattern.split('/').collect();

    let probe_one: String = segs
        .iter()
        .map(|s| {
            if *s == "**" {
                "__probe_dir__/__probe_sub__".to_string()
            } else {
                instantiate_segment_probe(s)
            }
        })
        .collect::<Vec<_>>()
        .join("/");

    let probe_zero: String = segs
        .iter()
        .filter(|s| **s != "**")
        .map(|s| instantiate_segment_probe(s))
        .collect::<Vec<_>>()
        .join("/");

    let mut out = vec![probe_one];
    if !probe_zero.is_empty() && probe_zero != out[0] {
        out.push(probe_zero);
    }
    out
}

fn instantiate_segment_probe(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    let mut chars = seg.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => out.push_str("__probe__"),
            '?' => out.push('x'),
            '[' => {
                let mut inner = String::new();
                for nc in chars.by_ref() {
                    if nc == ']' {
                        break;
                    }
                    inner.push(nc);
                }
                let sample = inner
                    .chars()
                    .find(|ch| *ch != '!' && *ch != '^' && *ch != '-')
                    .unwrap_or('a');
                out.push(sample);
            }
            other => out.push(other),
        }
    }
    if out.is_empty() {
        "__probe__".to_string()
    } else {
        out
    }
}
