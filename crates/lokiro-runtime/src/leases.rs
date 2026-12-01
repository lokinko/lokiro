//! Glob-based file lease conflict detection, scope containment, and TTL management.

use std::collections::{HashMap, HashSet};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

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
            let segs_a: Vec<&str> = ea.split('/').collect();
            for eb in &expanded_b {
                let segs_b: Vec<&str> = eb.split('/').collect();
                if path_segments_overlap(&segs_a, &segs_b) {
                    return Ok(true);
                }
            }
        }

        // Cross-check with globset's default (non-literal-separator) matcher only when a
        // rootless wildcard or cross-segment wildcard with compatible literal prefix/suffix
        // could still match across `/` boundaries.
        if needs_globset_probe(&expanded_a, &expanded_b) {
            return globset_probe_overlap(&expanded_a, &expanded_b);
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

#[derive(Debug, Clone)]
struct TrackedLease {
    lease: FileLease,
    seq: u64,
}

const MAX_RELEASE_TOMBSTONES: usize = 4096;

#[derive(Debug, Default)]
struct LeaseRegistry {
    leases: HashMap<String, TrackedLease>,
    /// Monotonic mutation sequence at which each lease ID was explicitly released/swept.
    /// Prevents stale `reconcile_workspace` snapshots captured prior to a release from
    /// resurrecting the released lease into memory.
    released_seqs: HashMap<String, u64>,
}

impl LeaseRegistry {
    fn record_release(&mut self, lease_id: String, seq: u64) {
        self.released_seqs.insert(lease_id, seq);
        if self.released_seqs.len() > MAX_RELEASE_TOMBSTONES {
            let mut seqs: Vec<u64> = self.released_seqs.values().copied().collect();
            seqs.sort_unstable();
            let cutoff = seqs[seqs.len() / 2];
            self.released_seqs.retain(|_, s| *s > cutoff);
        }
    }
}

/// Thread-safe in-memory file lease registry for runtime coordination and sweeping.
#[derive(Debug, Default)]
pub struct LeaseManager {
    state: RwLock<LeaseRegistry>,
    seq: AtomicU64,
}

impl LeaseManager {
    pub fn new() -> Self {
        Self {
            state: RwLock::new(LeaseRegistry::default()),
            seq: AtomicU64::new(0),
        }
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Returns the current monotonic mutation sequence for race-free reconciliation snapshots.
    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// Mirrors an authoritative `FileLease` (preserving its SQLite ID and expiry) into memory.
    pub fn track(&self, lease: FileLease) -> LokiroResult<()> {
        let seq = self.next_seq();
        let mut guard = self
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        guard.released_seqs.remove(&lease.id);

        // Remove any stale entry with a different ID representing the same logical lease key.
        let stale_ids: Vec<String> = guard
            .leases
            .iter()
            .filter_map(|(id, entry)| {
                if id != &lease.id
                    && entry.lease.workspace_id == lease.workspace_id
                    && entry.lease.task_id == lease.task_id
                    && entry.lease.agent_id == lease.agent_id
                    && entry.lease.glob_pattern == lease.glob_pattern
                    && entry.lease.exclusive == lease.exclusive
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        for stale_id in stale_ids {
            guard.leases.remove(&stale_id);
            guard.record_release(stale_id, seq);
        }

        guard
            .leases
            .insert(lease.id.clone(), TrackedLease { lease, seq });
        Ok(())
    }

    /// Releases a lease by its ID regardless of actor (used by director/system/store cleanup).
    pub fn release_by_id(&self, lease_id: &str) -> LokiroResult<Option<FileLease>> {
        let seq = self.next_seq();
        let mut guard = self
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;
        guard.record_release(lease_id.to_string(), seq);
        Ok(guard.leases.remove(lease_id).map(|entry| entry.lease))
    }

    /// Releases all in-memory leases held for `task_id`.
    pub fn release_for_task(&self, task_id: &str) -> LokiroResult<Vec<FileLease>> {
        let seq = self.next_seq();
        let mut guard = self
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;
        let ids: Vec<String> = guard
            .leases
            .iter()
            .filter_map(|(id, entry)| {
                if entry.lease.task_id == task_id {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        let mut removed = Vec::with_capacity(ids.len());
        for id in ids {
            guard.record_release(id.clone(), seq);
            if let Some(entry) = guard.leases.remove(&id) {
                removed.push(entry.lease);
            }
        }
        Ok(removed)
    }

    /// Releases all in-memory leases tagged with `run_id`.
    pub fn release_for_run(&self, run_id: &str) -> LokiroResult<Vec<FileLease>> {
        let seq = self.next_seq();
        let mut guard = self
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;
        let ids: Vec<String> = guard
            .leases
            .iter()
            .filter_map(|(id, entry)| {
                if entry.lease.run_id.as_deref() == Some(run_id) {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        let mut removed = Vec::with_capacity(ids.len());
        for id in ids {
            guard.record_release(id.clone(), seq);
            if let Some(entry) = guard.leases.remove(&id) {
                removed.push(entry.lease);
            }
        }
        Ok(removed)
    }

    /// Reconciles in-memory leases for `workspace_id` against an authoritative SQLite snapshot
    /// captured after `snapshot_seq`.
    ///
    /// - Leases in `workspace_id` with `entry.seq <= snapshot_seq` that are absent from
    ///   `active_leases` are removed (they were released or expired in SQLite).
    /// - Leases inserted concurrently (`entry.seq > snapshot_seq`) are preserved.
    /// - Leases explicitly released concurrently (`released_seq > snapshot_seq`) are never
    ///   resurrected from a stale snapshot.
    /// - Active leases from SQLite are upserted without rolling back newer expiry timestamps.
    pub fn reconcile_workspace(
        &self,
        workspace_id: &str,
        active_leases: Vec<FileLease>,
        snapshot_seq: u64,
    ) -> LokiroResult<()> {
        let active_ids: HashSet<String> = active_leases.iter().map(|l| l.id.clone()).collect();
        let mut guard = self
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        guard.leases.retain(|id, entry| {
            entry.lease.workspace_id != workspace_id
                || active_ids.contains(id)
                || entry.seq > snapshot_seq
        });

        for lease in active_leases {
            if lease.workspace_id != workspace_id {
                continue;
            }
            if guard
                .released_seqs
                .get(&lease.id)
                .is_some_and(|&rel_seq| rel_seq > snapshot_seq)
            {
                continue;
            }
            match guard.leases.get_mut(&lease.id) {
                Some(existing) => {
                    if lease.expires_at >= existing.lease.expires_at {
                        existing.lease = lease;
                    }
                }
                None => {
                    guard.released_seqs.remove(&lease.id);
                    let seq = self.next_seq();
                    guard
                        .leases
                        .insert(lease.id.clone(), TrackedLease { lease, seq });
                }
            }
        }

        Ok(())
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
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        // Prune expired entries opportunistically? Keep sweep_expired explicit, just ignore expired here.
        if let Some(existing) = guard.leases.values_mut().find(|entry| {
            let l = &entry.lease;
            l.workspace_id == req.workspace_id
                && l.task_id == req.task_id
                && l.agent_id == req.agent_id
                && l.glob_pattern == normalized
                && l.exclusive == req.exclusive
                && !LeaseEvaluator::is_expired(l, now)
        }) {
            existing.lease.expires_at = new_expires_at;
            existing.seq = self.next_seq();
            return Ok(existing.lease.clone());
        }

        let snapshot: Vec<FileLease> = guard.leases.values().map(|e| e.lease.clone()).collect();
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

        let seq = self.next_seq();
        guard.released_seqs.remove(&lease.id);
        guard.leases.insert(
            lease.id.clone(),
            TrackedLease {
                lease: lease.clone(),
                seq,
            },
        );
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
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        let existing = &guard
            .leases
            .get(lease_id)
            .ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?
            .lease;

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
            .leases
            .remove(lease_id)
            .ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?;
        let seq = self.next_seq();
        guard.record_release(lease_id.to_string(), seq);
        Ok(removed.lease)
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
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        let entry = guard
            .leases
            .get_mut(lease_id)
            .ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?;
        let lease = &mut entry.lease;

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
        entry.seq = self.next_seq();
        Ok(lease.clone())
    }

    /// Removes and returns all leases whose TTL has expired at or before `now`.
    pub fn sweep_expired(&self, now: DateTime<Utc>) -> LokiroResult<Vec<FileLease>> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;

        let expired_ids: Vec<String> = guard
            .leases
            .iter()
            .filter_map(|(id, entry)| {
                if LeaseEvaluator::is_expired(&entry.lease, now) {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();

        let seq = if expired_ids.is_empty() {
            0
        } else {
            self.next_seq()
        };
        let mut expired = Vec::with_capacity(expired_ids.len());
        for id in expired_ids {
            guard.record_release(id.clone(), seq);
            if let Some(entry) = guard.leases.remove(&id) {
                expired.push(entry.lease);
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
            .state
            .read()
            .map_err(|_| LokiroError::Internal("lease lock poisoned".to_string()))?;
        Ok(guard
            .leases
            .values()
            .filter(|e| {
                e.lease.workspace_id == workspace_id && !LeaseEvaluator::is_expired(&e.lease, now)
            })
            .map(|e| e.lease.clone())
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
    let mut dp = vec![false; m + 1];
    dp[m] = true;

    for j in (0..m).rev() {
        dp[j] = segs_b[j] == "**" && dp[j + 1];
    }

    for i in (0..n).rev() {
        let a_is_globstar = segs_a[i] == "**";
        let mut prev_diag = dp[m];
        dp[m] = a_is_globstar && dp[m];

        for j in (0..m).rev() {
            let saved_next_j = dp[j];
            let b_is_globstar = segs_b[j] == "**";

            let mut res = false;
            if a_is_globstar || b_is_globstar {
                res |= saved_next_j | dp[j + 1];
            }
            if !a_is_globstar
                && !b_is_globstar
                && prev_diag
                && segment_glob_overlaps(segs_a[i], segs_b[j])
            {
                res = true;
            }
            dp[j] = res;
            prev_diag = saved_next_j;
        }
    }

    dp[0]
}

fn path_segments_covered_by(sub: &[&str], sup: &[&str]) -> bool {
    let n = sub.len();
    let m = sup.len();
    let mut dp = vec![false; m + 1];
    dp[m] = true;

    for j in (0..m).rev() {
        dp[j] = sup[j] == "**" && dp[j + 1];
    }

    for i in (0..n).rev() {
        let sub_is_globstar = sub[i] == "**";
        let mut prev_diag = dp[m];
        dp[m] = false;

        for j in (0..m).rev() {
            let saved_next_j = dp[j];
            if sup[j] == "**" {
                dp[j] = dp[j + 1] | saved_next_j;
            } else if sub_is_globstar {
                // A recursive pattern is only covered if sup[j] is `**` (handled above).
                dp[j] = false;
            } else {
                dp[j] = prev_diag && segment_covered_by(sub[i], sup[j]);
            }
            prev_diag = saved_next_j;
        }
    }

    dp[0]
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
    if !a.contains('*') && !a.contains('?') && !b.contains('*') && !b.contains('?') {
        return false;
    }

    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let n = ac.len();
    let m = bc.len();
    let mut dp = vec![false; m + 1];
    dp[m] = true;

    for j in (0..m).rev() {
        dp[j] = bc[j] == '*' && dp[j + 1];
    }

    for i in (0..n).rev() {
        let a_star = ac[i] == '*';
        let mut prev_diag = dp[m];
        dp[m] = a_star && dp[m];

        for j in (0..m).rev() {
            let saved_next_j = dp[j];
            let b_star = bc[j] == '*';

            let mut res = false;
            if a_star || b_star {
                res |= saved_next_j | dp[j + 1];
            }
            if !a_star
                && !b_star
                && prev_diag
                && (ac[i] == '?' || bc[j] == '?' || ac[i] == bc[j])
            {
                res = true;
            }
            dp[j] = res;
            prev_diag = saved_next_j;
        }
    }

    dp[0]
}

fn has_glob_wildcard(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[')
}

fn has_non_globstar_wildcard(pattern: &str) -> bool {
    pattern
        .split('/')
        .any(|seg| seg != "**" && has_glob_wildcard(seg))
}

fn literal_prefix(pattern: &str) -> &str {
    let end = pattern.find(['*', '?', '[']).unwrap_or(pattern.len());
    let prefix = &pattern[..end];
    if pattern[end..].starts_with("**") {
        prefix.strip_suffix('/').unwrap_or(prefix)
    } else {
        prefix
    }
}

fn literal_suffix(pattern: &str) -> &str {
    if pattern.contains('[') && !pattern.contains(']') {
        return "";
    }
    match pattern.rfind(['*', '?', '[', ']']) {
        Some(idx) => &pattern[idx + 1..],
        None => pattern,
    }
}

fn needs_globset_probe(patterns_a: &[String], patterns_b: &[String]) -> bool {
    for pa in patterns_a {
        let a_rootless = !pa.contains('/') && has_glob_wildcard(pa);
        let a_seg_wc = has_non_globstar_wildcard(pa);
        let a_prefix = literal_prefix(pa);
        let a_suffix = literal_suffix(pa);

        for pb in patterns_b {
            let b_rootless = !pb.contains('/') && has_glob_wildcard(pb);
            let b_seg_wc = has_non_globstar_wildcard(pb);

            if !a_rootless && !b_rootless && !a_seg_wc && !b_seg_wc {
                continue;
            }

            let b_prefix = literal_prefix(pb);
            if !a_prefix.starts_with(b_prefix) && !b_prefix.starts_with(a_prefix) {
                continue;
            }

            let b_suffix = literal_suffix(pb);
            if !a_suffix.ends_with(b_suffix) && !b_suffix.ends_with(a_suffix) {
                continue;
            }

            return true;
        }
    }
    false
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
    ) && !sup_prefix.contains('?')
        && !sup_prefix.contains('[')
        && !sup_suffix.contains('?')
        && !sup_suffix.contains('[')
    {
        return sub.starts_with(sup_prefix)
            && sub.ends_with(sup_suffix)
            && sub.len() >= sup_prefix.len() + sup_suffix.len();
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
