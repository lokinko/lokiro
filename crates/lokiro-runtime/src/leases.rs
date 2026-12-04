//! Glob-based file lease conflict detection, scope containment, and TTL management.

use std::collections::{HashMap, HashSet};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Duration, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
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
    pub fn normalize_glob(raw: &str) -> LokiroResult<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(LokiroError::PolicyViolation("glob pattern cannot be empty".into()));
        }
        let slashed = trimmed.replace('\\', "/");
        if slashed.starts_with('/') {
            return Err(LokiroError::PolicyViolation(format!("absolute path not allowed in lease glob: {raw}")));
        }
        let bytes = slashed.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Err(LokiroError::PolicyViolation(format!("drive-qualified path not allowed in lease glob: {raw}")));
        }

        let had_trailing_slash = slashed.ends_with('/');
        let mut parts = Vec::new();
        for seg in slashed.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                return Err(LokiroError::PolicyViolation(format!("parent traversal '..' not allowed in lease glob: {raw}")));
            }
            parts.push(seg);
        }
        if parts.is_empty() {
            return Err(LokiroError::PolicyViolation(format!("glob pattern resolves to empty relative path: {raw}")));
        }

        let mut normalized = parts.join("/");
        if had_trailing_slash && parts.last() != Some(&"**") {
            normalized.push_str("/**");
        }
        Ok(normalized)
    }

    pub fn is_expired(lease: &FileLease, now: DateTime<Utc>) -> bool {
        lease.expires_at <= now
    }

    pub fn filter_active<'a>(leases: &'a [FileLease], workspace_id: &str, now: DateTime<Utc>) -> Vec<&'a FileLease> {
        leases.iter().filter(|l| l.workspace_id == workspace_id && !Self::is_expired(l, now)).collect()
    }

    pub fn patterns_overlap(pattern_a: &str, pattern_b: &str) -> LokiroResult<bool> {
        let norm_a = Self::normalize_glob(pattern_a)?;
        let norm_b = Self::normalize_glob(pattern_b)?;
        if Self::is_universal_glob(&norm_a) || Self::is_universal_glob(&norm_b) || norm_a == norm_b {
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
        if needs_globset_probe(&expanded_a, &expanded_b) {
            return globset_probe_overlap(&expanded_a, &expanded_b);
        }
        Ok(false)
    }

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

    pub fn is_pattern_covered(requested: &str, allowed_scopes: &[String]) -> LokiroResult<bool> {
        let req_expanded = expand_braces(&Self::normalize_glob(requested)?, 32);
        for allowed in allowed_scopes {
            let norm_allowed = Self::normalize_glob(allowed)?;
            if Self::is_universal_glob(&norm_allowed) {
                return Ok(true);
            }
            let allowed_expanded = expand_braces(&norm_allowed, 32);
            let covered = req_expanded.iter().all(|req| {
                let req_segs: Vec<&str> = req.split('/').collect();
                allowed_expanded.iter().any(|sup| {
                    let sup_segs: Vec<&str> = sup.split('/').collect();
                    path_segments_covered_by(&req_segs, &sup_segs)
                })
            });
            if covered {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn validate_task_lease_scope(task: &TaskNode, glob_pattern: &str, exclusive: bool) -> LokiroResult<String> {
        let normalized = Self::normalize_glob(glob_pattern)?;
        if task.isolation_mode == IsolationMode::ReadOnly && exclusive {
            return Err(LokiroError::PolicyViolation(format!(
                "task {} is ReadOnly and cannot acquire exclusive write lease on {normalized}",
                task.id
            )));
        }
        if exclusive {
            if !task.write_scope.is_empty() && !Self::is_pattern_covered(&normalized, &task.write_scope)? {
                return Err(LokiroError::PolicyViolation(format!(
                    "lease pattern '{normalized}' is outside task {} write_scope {:?}",
                    task.id, task.write_scope
                )));
            }
        } else if (!task.read_scope.is_empty() || !task.write_scope.is_empty())
            && !(!task.read_scope.is_empty() && Self::is_pattern_covered(&normalized, &task.read_scope)?)
            && !(!task.write_scope.is_empty() && Self::is_pattern_covered(&normalized, &task.write_scope)?)
        {
            return Err(LokiroError::PolicyViolation(format!(
                "shared lease pattern '{normalized}' is outside task {} read/write scopes",
                task.id
            )));
        }
        Ok(normalized)
    }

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
            if existing.workspace_id != workspace_id
                || Self::is_expired(existing, now)
                || (existing.task_id == task_id && existing.agent_id == agent_id)
                || (!exclusive && !existing.exclusive)
            {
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

fn same_logical_key(lease: &FileLease, ws: &str, task: &str, agent: &str, glob: &str, exclusive: bool) -> bool {
    lease.workspace_id == ws
        && lease.task_id == task
        && lease.agent_id == agent
        && lease.glob_pattern == glob
        && lease.exclusive == exclusive
}

/// Thread-safe in-memory file lease registry for runtime coordination and sweeping.
#[derive(Debug, Default)]
pub struct LeaseManager {
    state: RwLock<LeaseRegistry>,
    seq: AtomicU64,
}

impl LeaseManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn read_state(&self) -> LokiroResult<RwLockReadGuard<'_, LeaseRegistry>> {
        self.state.read().map_err(|_| LokiroError::Internal("lease lock poisoned".into()))
    }

    fn write_state(&self) -> LokiroResult<RwLockWriteGuard<'_, LeaseRegistry>> {
        self.state.write().map_err(|_| LokiroError::Internal("lease lock poisoned".into()))
    }

    fn remove_where(&self, always_bump_seq: bool, pred: impl Fn(&FileLease) -> bool) -> LokiroResult<Vec<FileLease>> {
        let mut guard = self.write_state()?;
        let ids: Vec<String> = guard
            .leases
            .iter()
            .filter(|(_, e)| pred(&e.lease))
            .map(|(id, _)| id.clone())
            .collect();
        let seq = if always_bump_seq || !ids.is_empty() { self.next_seq() } else { 0 };
        let mut removed = Vec::with_capacity(ids.len());
        for id in ids {
            guard.record_release(id.clone(), seq);
            if let Some(entry) = guard.leases.remove(&id) {
                removed.push(entry.lease);
            }
        }
        Ok(removed)
    }

    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    pub fn track(&self, lease: FileLease) -> LokiroResult<()> {
        let seq = self.next_seq();
        let mut guard = self.write_state()?;
        guard.released_seqs.remove(&lease.id);
        let stale_ids: Vec<String> = guard
            .leases
            .iter()
            .filter(|&(id, e)| {
                id != &lease.id
                    && same_logical_key(&e.lease, &lease.workspace_id, &lease.task_id, &lease.agent_id, &lease.glob_pattern, lease.exclusive)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for stale_id in stale_ids {
            guard.leases.remove(&stale_id);
            guard.record_release(stale_id, seq);
        }
        guard.leases.insert(lease.id.clone(), TrackedLease { lease, seq });
        Ok(())
    }

    pub fn release_by_id(&self, lease_id: &str) -> LokiroResult<Option<FileLease>> {
        let seq = self.next_seq();
        let mut guard = self.write_state()?;
        guard.record_release(lease_id.into(), seq);
        Ok(guard.leases.remove(lease_id).map(|e| e.lease))
    }

    pub fn release_for_task(&self, task_id: &str) -> LokiroResult<Vec<FileLease>> {
        self.remove_where(true, |l| l.task_id == task_id)
    }

    pub fn release_for_run(&self, run_id: &str) -> LokiroResult<Vec<FileLease>> {
        self.remove_where(true, |l| l.run_id.as_deref() == Some(run_id))
    }

    pub fn reconcile_workspace(&self, workspace_id: &str, active_leases: Vec<FileLease>, snapshot_seq: u64) -> LokiroResult<()> {
        let active_ids: HashSet<String> = active_leases.iter().map(|l| l.id.clone()).collect();
        let mut guard = self.write_state()?;
        guard.leases.retain(|id, e| e.lease.workspace_id != workspace_id || active_ids.contains(id) || e.seq > snapshot_seq);
        for lease in active_leases {
            if lease.workspace_id != workspace_id
                || guard.released_seqs.get(&lease.id).is_some_and(|&s| s > snapshot_seq)
            {
                continue;
            }
            match guard.leases.get_mut(&lease.id) {
                Some(existing) if lease.expires_at >= existing.lease.expires_at => existing.lease = lease,
                Some(_) => {}
                None => {
                    guard.released_seqs.remove(&lease.id);
                    let seq = self.next_seq();
                    guard.leases.insert(lease.id.clone(), TrackedLease { lease, seq });
                }
            }
        }
        Ok(())
    }

    pub fn acquire(&self, req: LeaseAcquireRequest, now: DateTime<Utc>) -> LokiroResult<FileLease> {
        let normalized = LeaseEvaluator::normalize_glob(&req.glob_pattern)?;
        let new_expires_at = now + Duration::seconds(clamp_ttl(req.ttl_seconds) as i64);
        let mut guard = self.write_state()?;

        if let Some(existing) = guard.leases.values_mut().find(|e| {
            same_logical_key(&e.lease, &req.workspace_id, &req.task_id, &req.agent_id, &normalized, req.exclusive)
                && !LeaseEvaluator::is_expired(&e.lease, now)
        }) {
            existing.lease.expires_at = new_expires_at;
            existing.seq = self.next_seq();
            return Ok(existing.lease.clone());
        }

        let snapshot: Vec<FileLease> = guard.leases.values().map(|e| e.lease.clone()).collect();
        if let Some(first) = LeaseEvaluator::find_conflicts(
            &req.workspace_id,
            &req.task_id,
            &req.agent_id,
            &normalized,
            req.exclusive,
            &snapshot,
            now,
        )?
        .first()
        {
            let kind = if first.exclusive { "exclusive" } else { "shared" };
            return Err(LokiroError::LeaseDenied(format!(
                "pattern '{normalized}' conflicts with active {kind} lease '{}' held by agent '{}' on task '{}'",
                first.glob_pattern, first.agent_id, first.task_id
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
        guard.leases.insert(lease.id.clone(), TrackedLease { lease: lease.clone(), seq });
        Ok(lease)
    }

    pub fn release(&self, workspace_id: &str, lease_id: &str, agent_id: &str) -> LokiroResult<FileLease> {
        let mut guard = self.write_state()?;
        let existing = &guard.leases.get(lease_id).ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?.lease;
        if existing.workspace_id != workspace_id {
            return Err(LokiroError::NotFound(format!("lease {lease_id}")));
        }
        if existing.agent_id != agent_id {
            return Err(LokiroError::PolicyViolation(format!(
                "agent '{agent_id}' cannot release lease '{lease_id}' owned by '{}'",
                existing.agent_id
            )));
        }
        let removed = guard.leases.remove(lease_id).ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?;
        let seq = self.next_seq();
        guard.record_release(lease_id.into(), seq);
        Ok(removed.lease)
    }

    pub fn renew(&self, lease_id: &str, agent_id: &str, ttl_seconds: Option<u64>, now: DateTime<Utc>) -> LokiroResult<FileLease> {
        let ttl = clamp_ttl(ttl_seconds);
        let mut guard = self.write_state()?;
        let entry = guard.leases.get_mut(lease_id).ok_or_else(|| LokiroError::NotFound(format!("lease {lease_id}")))?;
        if entry.lease.agent_id != agent_id {
            return Err(LokiroError::PolicyViolation(format!(
                "agent '{agent_id}' cannot renew lease '{lease_id}' owned by '{}'",
                entry.lease.agent_id
            )));
        }
        if LeaseEvaluator::is_expired(&entry.lease, now) {
            return Err(LokiroError::LeaseDenied(format!("lease '{lease_id}' already expired at {}", entry.lease.expires_at)));
        }
        entry.lease.expires_at = now + Duration::seconds(ttl as i64);
        entry.seq = self.next_seq();
        Ok(entry.lease.clone())
    }

    pub fn sweep_expired(&self, now: DateTime<Utc>) -> LokiroResult<Vec<FileLease>> {
        self.remove_where(false, |l| LeaseEvaluator::is_expired(l, now))
    }

    pub fn active_leases(&self, workspace_id: &str, now: DateTime<Utc>) -> LokiroResult<Vec<FileLease>> {
        let guard = self.read_state()?;
        Ok(guard
            .leases
            .values()
            .filter(|e| e.lease.workspace_id == workspace_id && !LeaseEvaluator::is_expired(&e.lease, now))
            .map(|e| e.lease.clone())
            .collect())
    }
}

fn clamp_ttl(ttl: Option<u64>) -> u64 {
    ttl.unwrap_or(DEFAULT_LEASE_TTL_SECONDS).clamp(1, MAX_LEASE_TTL_SECONDS)
}

fn expand_braces(pattern: &str, max_variants: usize) -> Vec<String> {
    let Some(open) = pattern.find('{') else { return vec![pattern.into()]; };
    let Some(rel_close) = pattern[open..].find('}') else { return vec![pattern.into()]; };
    let (prefix, inner, suffix) = (&pattern[..open], &pattern[open + 1..open + rel_close], &pattern[open + rel_close + 1..]);
    let mut out = Vec::new();
    for choice in inner.split(',') {
        for expanded in expand_braces(&format!("{prefix}{choice}{suffix}"), max_variants) {
            out.push(expanded);
            if out.len() >= max_variants {
                return out;
            }
        }
    }
    if out.is_empty() { vec![pattern.into()] } else { out }
}

fn wildcard_overlap_dp<T: Copy>(
    a: &[T],
    b: &[T],
    is_star: impl Fn(T) -> bool,
    elem_overlaps: impl Fn(T, T) -> bool,
) -> bool {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![false; m + 1];
    dp[m] = true;
    for j in (0..m).rev() {
        dp[j] = is_star(b[j]) && dp[j + 1];
    }
    for i in (0..n).rev() {
        let a_star = is_star(a[i]);
        let mut prev_diag = dp[m];
        dp[m] = a_star && dp[m];
        for j in (0..m).rev() {
            let saved = dp[j];
            dp[j] = if a_star || is_star(b[j]) {
                saved | dp[j + 1]
            } else {
                prev_diag && elem_overlaps(a[i], b[j])
            };
            prev_diag = saved;
        }
    }
    dp[0]
}

fn path_segments_overlap(segs_a: &[&str], segs_b: &[&str]) -> bool {
    wildcard_overlap_dp(segs_a, segs_b, |s| s == "**", segment_glob_overlaps)
}

fn path_segments_covered_by(sub: &[&str], sup: &[&str]) -> bool {
    let (n, m) = (sub.len(), sup.len());
    let mut dp = vec![false; m + 1];
    dp[m] = true;
    for j in (0..m).rev() {
        dp[j] = sup[j] == "**" && dp[j + 1];
    }
    for i in (0..n).rev() {
        let mut prev_diag = dp[m];
        dp[m] = false;
        for j in (0..m).rev() {
            let saved = dp[j];
            dp[j] = if sup[j] == "**" {
                dp[j + 1] | saved
            } else if sub[i] == "**" {
                false
            } else {
                prev_diag && segment_covered_by(sub[i], sup[j])
            };
            prev_diag = saved;
        }
    }
    dp[0]
}

fn segment_glob_overlaps(a: &str, b: &str) -> bool {
    if a == "*" || b == "*" || a == b || a.contains('[') || b.contains('[') {
        return true;
    }
    if !a.contains(['*', '?']) && !b.contains(['*', '?']) {
        return false;
    }
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    wildcard_overlap_dp(&ac, &bc, |c| c == '*', |x, y| x == '?' || y == '?' || x == y)
}

fn has_glob_wildcard(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

fn has_non_globstar_wildcard(pattern: &str) -> bool {
    pattern.split('/').any(|seg| seg != "**" && has_glob_wildcard(seg))
}

fn literal_prefix(pattern: &str) -> &str {
    let end = pattern.find(['*', '?', '[']).unwrap_or(pattern.len());
    let prefix = &pattern[..end];
    if pattern[end..].starts_with("**") { prefix.strip_suffix('/').unwrap_or(prefix) } else { prefix }
}

fn literal_suffix(pattern: &str) -> &str {
    if pattern.contains('[') && !pattern.contains(']') {
        return "";
    }
    pattern.rfind(['*', '?', '[', ']']).map_or(pattern, |idx| &pattern[idx + 1..])
}

fn needs_globset_probe(patterns_a: &[String], patterns_b: &[String]) -> bool {
    for pa in patterns_a {
        let a_wc = (!pa.contains('/') && has_glob_wildcard(pa)) || has_non_globstar_wildcard(pa);
        let (a_pfx, a_sfx) = (literal_prefix(pa), literal_suffix(pa));
        for pb in patterns_b {
            let b_wc = (!pb.contains('/') && has_glob_wildcard(pb)) || has_non_globstar_wildcard(pb);
            if !a_wc && !b_wc {
                continue;
            }
            let (b_pfx, b_sfx) = (literal_prefix(pb), literal_suffix(pb));
            if (a_pfx.starts_with(b_pfx) || b_pfx.starts_with(a_pfx))
                && (a_sfx.ends_with(b_sfx) || b_sfx.ends_with(a_sfx))
            {
                return true;
            }
        }
    }
    false
}

fn segment_covered_by(sub: &str, sup: &str) -> bool {
    if sup == "*" || sub == sup {
        return true;
    }
    if has_glob_wildcard(sub) {
        return segment_glob_subset_simple(sub, sup);
    }
    Glob::new(sup).is_ok_and(|g| g.compile_matcher().is_match(sub))
}

fn segment_glob_subset_simple(sub: &str, sup: &str) -> bool {
    if !has_glob_wildcard(sup) {
        return sub == sup;
    }
    if let Some((pfx, sfx)) = sup.split_once('*')
        && !sfx.contains('*')
        && !pfx.contains(['?', '['])
        && !sfx.contains(['?', '['])
    {
        return sub.starts_with(pfx) && sub.ends_with(sfx) && sub.len() >= pfx.len() + sfx.len();
    }
    false
}

fn globset_probe_overlap(patterns_a: &[String], patterns_b: &[String]) -> LokiroResult<bool> {
    let (set_a, set_b) = (build_globset(patterns_a)?, build_globset(patterns_b)?);
    let hits = |set: &GlobSet, pats: &[String]| pats.iter().flat_map(|p| make_probes(p)).any(|pr| set.is_match(pr));
    Ok(hits(&set_a, patterns_b) || hits(&set_b, patterns_a))
}

fn build_globset(patterns: &[String]) -> LokiroResult<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        builder.add(Glob::new(p).map_err(|err| LokiroError::Validation(format!("invalid glob '{p}': {err}")))?);
    }
    builder.build().map_err(|err| LokiroError::Validation(format!("failed to compile globset: {err}")))
}

fn make_probes(pattern: &str) -> Vec<String> {
    let segs: Vec<&str> = pattern.split('/').collect();
    let probe_one = segs
        .iter()
        .map(|&s| if s == "**" { "__probe_dir__/__probe_sub__".into() } else { instantiate_segment_probe(s) })
        .collect::<Vec<_>>()
        .join("/");
    let probe_zero = segs
        .iter()
        .filter(|&&s| s != "**")
        .map(|&s| instantiate_segment_probe(s))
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
    let mut chars = seg.chars();
    while let Some(c) = chars.next() {
        match c {
            '*' => out.push_str("__probe__"),
            '?' => out.push('x'),
            '[' => {
                let sample = chars
                    .by_ref()
                    .take_while(|&nc| nc != ']')
                    .find(|&ch| !matches!(ch, '!' | '^' | '-'))
                    .unwrap_or('a');
                out.push(sample);
            }
            other => out.push(other),
        }
    }
    if out.is_empty() { "__probe__".into() } else { out }
}
