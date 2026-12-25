//! Glob-based file lease conflict detection, scope containment, and TTL management.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{RwLock, RwLockWriteGuard};

use chrono::{DateTime, Duration, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use lokiro_core::{FileLease, IsolationMode, LokiroError, LokiroResult, TaskNode};
use uuid::Uuid;

/// Default file lease TTL in seconds (5 minutes).
pub const DEFAULT_LEASE_TTL_SECONDS: u64 = 300;
/// Maximum allowed file lease TTL in seconds (1 hour).
pub const MAX_LEASE_TTL_SECONDS: u64 = 3600;
const MAX_RELEASE_TOMBSTONES: usize = 4096;

/// Evaluates path/glob normalization, overlap detection, scope containment, and lease TTLs.
#[derive(Debug, Default, Clone, Copy)]
pub struct LeaseEvaluator;

impl LeaseEvaluator {
    /// Normalizes a path or glob pattern for cross-platform comparison.
    pub fn normalize_glob(raw: &str) -> LokiroResult<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() { return policy_err("glob pattern cannot be empty"); }
        let slashed = trimmed.replace('\\', "/");
        if slashed.starts_with('/') { return policy_err(format!("absolute path not allowed in lease glob: {raw}")); }
        let b = slashed.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return policy_err(format!("drive-qualified path not allowed in lease glob: {raw}"));
        }
        let mut parts = Vec::new();
        for seg in slashed.split('/').filter(|s| !s.is_empty() && *s != ".") {
            if seg == ".." { return policy_err(format!("parent traversal '..' not allowed in lease glob: {raw}")); }
            parts.push(seg);
        }
        if parts.is_empty() { return policy_err(format!("glob pattern resolves to empty relative path: {raw}")); }
        let mut norm = parts.join("/");
        if slashed.ends_with('/') && parts.last() != Some(&"**") { norm.push_str("/**"); }
        Ok(norm)
    }

    pub fn is_expired(lease: &FileLease, now: DateTime<Utc>) -> bool { lease.expires_at <= now }

    pub fn filter_active<'a>(leases: &'a [FileLease], workspace_id: &str, now: DateTime<Utc>) -> Vec<&'a FileLease> {
        leases.iter().filter(|l| l.workspace_id == workspace_id && !Self::is_expired(l, now)).collect()
    }

    pub fn patterns_overlap(pattern_a: &str, pattern_b: &str) -> LokiroResult<bool> {
        let (norm_a, norm_b) = (Self::normalize_glob(pattern_a)?, Self::normalize_glob(pattern_b)?);
        if is_universal_glob(&norm_a) || is_universal_glob(&norm_b) || norm_a == norm_b { return Ok(true); }
        let (exp_a, exp_b) = (expand_braces(&norm_a, 32), expand_braces(&norm_b, 32));
        let hit = exp_a.iter().any(|ea| {
            let sa = split_segs(ea);
            exp_b.iter().any(|eb| wildcard_dp(&sa, &split_segs(eb), |s| s == "**", |s| s == "**", segment_glob_overlaps))
        });
        Ok(hit || (needs_globset_probe(&exp_a, &exp_b) && globset_probe_overlap(&exp_a, &exp_b)?))
    }

    pub fn scopes_overlap(scopes_a: &[String], scopes_b: &[String]) -> LokiroResult<bool> {
        for pa in scopes_a { for pb in scopes_b { if Self::patterns_overlap(pa, pb)? { return Ok(true); } } }
        Ok(false)
    }

    pub fn is_pattern_covered(requested: &str, allowed_scopes: &[String]) -> LokiroResult<bool> {
        let req_exp = expand_braces(&Self::normalize_glob(requested)?, 32);
        for allowed in allowed_scopes {
            let norm_allowed = Self::normalize_glob(allowed)?;
            if is_universal_glob(&norm_allowed) { return Ok(true); }
            let sup_exp = expand_braces(&norm_allowed, 32);
            if req_exp.iter().all(|req| {
                let sub = split_segs(req);
                sup_exp.iter().any(|sup| wildcard_dp(&sub, &split_segs(sup), |_| false, |s| s == "**", |a, b| a != "**" && segment_covered_by(a, b)))
            }) { return Ok(true); }
        }
        Ok(false)
    }

    pub fn validate_task_lease_scope(task: &TaskNode, glob_pattern: &str, exclusive: bool) -> LokiroResult<String> {
        let norm = Self::normalize_glob(glob_pattern)?;
        if task.isolation_mode == IsolationMode::ReadOnly && exclusive {
            return policy_err(format!("task {} is ReadOnly and cannot acquire exclusive write lease on {norm}", task.id));
        }
        let covered_in = |scopes: &[String]| -> LokiroResult<bool> { Ok(!scopes.is_empty() && Self::is_pattern_covered(&norm, scopes)?) };
        if exclusive && !task.write_scope.is_empty() && !Self::is_pattern_covered(&norm, &task.write_scope)? {
            return policy_err(format!("lease pattern '{norm}' is outside task {} write_scope {:?}", task.id, task.write_scope));
        }
        if !exclusive && (!task.read_scope.is_empty() || !task.write_scope.is_empty()) && !covered_in(&task.read_scope)? && !covered_in(&task.write_scope)? {
            return policy_err(format!("shared lease pattern '{norm}' is outside task {} read/write scopes", task.id));
        }
        Ok(norm)
    }

    pub fn find_conflicts<'a>(
        workspace_id: &str, task_id: &str, agent_id: &str, glob_pattern: &str,
        exclusive: bool, leases: &'a [FileLease], now: DateTime<Utc>,
    ) -> LokiroResult<Vec<&'a FileLease>> {
        let norm_req = Self::normalize_glob(glob_pattern)?;
        find_conflicts_iter(workspace_id, task_id, agent_id, &norm_req, exclusive, leases.iter(), now)
    }
}

/// Request payload for acquiring or renewing a file lease.
#[derive(Debug, Clone)]
pub struct LeaseAcquireRequest {
    pub workspace_id: String, pub run_id: Option<String>, pub task_id: String, pub agent_id: String,
    pub glob_pattern: String, pub exclusive: bool, pub ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone)]
struct TrackedLease { lease: FileLease, seq: u64 }

#[derive(Debug, Default)]
struct LeaseRegistry { leases: HashMap<String, TrackedLease>, released_seqs: HashMap<String, u64> }

impl LeaseRegistry {
    fn insert_tracked(&mut self, lease: FileLease, seq: u64) {
        self.released_seqs.remove(&lease.id);
        self.leases.insert(lease.id.clone(), TrackedLease { lease, seq });
    }
    fn record_release(&mut self, lease_id: String, seq: u64) {
        self.released_seqs.insert(lease_id, seq);
        if self.released_seqs.len() > MAX_RELEASE_TOMBSTONES {
            let mut seqs: Vec<u64> = self.released_seqs.values().copied().collect();
            seqs.sort_unstable();
            let cutoff = seqs[seqs.len() / 2];
            self.released_seqs.retain(|_, s| *s > cutoff);
        }
    }
    fn release_id(&mut self, lease_id: &str, seq: u64) -> Option<FileLease> {
        self.record_release(lease_id.into(), seq);
        self.leases.remove(lease_id).map(|e| e.lease)
    }
    fn remove_matching(&mut self, seq: u64, pred: impl Fn(&FileLease) -> bool) -> Vec<FileLease> {
        let ids: Vec<String> = self.leases.iter().filter(|(_, e)| pred(&e.lease)).map(|(id, _)| id.clone()).collect();
        ids.into_iter().filter_map(|id| self.release_id(&id, seq)).collect()
    }
}

/// Thread-safe in-memory file lease registry for runtime coordination and sweeping.
#[derive(Debug, Default)]
pub struct LeaseManager { state: RwLock<LeaseRegistry>, seq: AtomicU64 }

impl LeaseManager {
    pub fn new() -> Self { Self::default() }
    pub fn current_seq(&self) -> u64 { self.seq.load(Ordering::Acquire) }
    fn next_seq(&self) -> u64 { self.seq.fetch_add(1, Ordering::AcqRel) + 1 }
    fn write_state(&self) -> LokiroResult<RwLockWriteGuard<'_, LeaseRegistry>> { self.state.write().map_err(lock_poisoned) }

    fn extend_entry(&self, entry: &mut TrackedLease, expires_at: DateTime<Utc>) -> FileLease {
        entry.lease.expires_at = expires_at;
        entry.seq = self.next_seq();
        entry.lease.clone()
    }
    fn remove_where(&self, always_bump_seq: bool, pred: impl Fn(&FileLease) -> bool) -> LokiroResult<Vec<FileLease>> {
        let mut guard = self.write_state()?;
        if !always_bump_seq && !guard.leases.values().any(|e| pred(&e.lease)) { return Ok(Vec::new()); }
        let seq = self.next_seq();
        Ok(guard.remove_matching(seq, pred))
    }

    pub fn track(&self, lease: FileLease) -> LokiroResult<()> {
        let seq = self.next_seq();
        let mut guard = self.write_state()?;
        guard.remove_matching(seq, |e| {
            e.id != lease.id && same_logical_key(e, &lease.workspace_id, &lease.task_id, &lease.agent_id, &lease.glob_pattern, lease.exclusive)
        });
        guard.insert_tracked(lease, seq);
        Ok(())
    }

    pub fn release_by_id(&self, lease_id: &str) -> LokiroResult<Option<FileLease>> {
        let seq = self.next_seq();
        Ok(self.write_state()?.release_id(lease_id, seq))
    }

    pub fn release_for_task(&self, task_id: &str) -> LokiroResult<Vec<FileLease>> { self.remove_where(true, |l| l.task_id == task_id) }
    pub fn release_for_run(&self, run_id: &str) -> LokiroResult<Vec<FileLease>> { self.remove_where(true, |l| l.run_id.as_deref() == Some(run_id)) }
    pub fn sweep_expired(&self, now: DateTime<Utc>) -> LokiroResult<Vec<FileLease>> { self.remove_where(false, |l| LeaseEvaluator::is_expired(l, now)) }

    pub fn reconcile_workspace(&self, workspace_id: &str, active_leases: Vec<FileLease>, snapshot_seq: u64) -> LokiroResult<()> {
        let mut guard = self.write_state()?;
        { let ids: HashSet<&str> = active_leases.iter().map(|l| l.id.as_str()).collect();
          guard.leases.retain(|id, e| e.lease.workspace_id != workspace_id || ids.contains(id.as_str()) || e.seq > snapshot_seq); }
        for lease in active_leases {
            if lease.workspace_id != workspace_id || guard.released_seqs.get(&lease.id).is_some_and(|&s| s > snapshot_seq) { continue; }
            match guard.leases.get_mut(&lease.id) {
                Some(existing) if lease.expires_at >= existing.lease.expires_at => existing.lease = lease,
                Some(_) => {}
                None => { let seq = self.next_seq(); guard.insert_tracked(lease, seq); }
            }
        }
        Ok(())
    }

    pub fn acquire(&self, req: LeaseAcquireRequest, now: DateTime<Utc>) -> LokiroResult<FileLease> {
        let (normalized, new_expires_at) = (LeaseEvaluator::normalize_glob(&req.glob_pattern)?, compute_expires_at(now, req.ttl_seconds));
        let mut guard = self.write_state()?;
        if let Some(existing) = guard.leases.values_mut().find(|e| {
            same_logical_key(&e.lease, &req.workspace_id, &req.task_id, &req.agent_id, &normalized, req.exclusive) && !LeaseEvaluator::is_expired(&e.lease, now)
        }) { return Ok(self.extend_entry(existing, new_expires_at)); }

        let conflict_msg = find_conflicts_iter(
            &req.workspace_id, &req.task_id, &req.agent_id, &normalized, req.exclusive,
            guard.leases.values().map(|e| &e.lease), now,
        )?.first().map(|c| {
            let kind = if c.exclusive { "exclusive" } else { "shared" };
            format!("pattern '{normalized}' conflicts with active {kind} lease '{}' held by agent '{}' on task '{}'", c.glob_pattern, c.agent_id, c.task_id)
        });
        if let Some(msg) = conflict_msg { return Err(LokiroError::LeaseDenied(msg)); }

        let lease = FileLease {
            id: Uuid::new_v4().to_string(), workspace_id: req.workspace_id, run_id: req.run_id, task_id: req.task_id,
            agent_id: req.agent_id, glob_pattern: normalized, exclusive: req.exclusive, acquired_at: now, expires_at: new_expires_at,
        };
        let seq = self.next_seq();
        guard.insert_tracked(lease.clone(), seq);
        Ok(lease)
    }

    pub fn release(&self, workspace_id: &str, lease_id: &str, agent_id: &str) -> LokiroResult<FileLease> {
        let mut guard = self.write_state()?;
        let existing = guard.leases.get(lease_id).filter(|e| e.lease.workspace_id == workspace_id).ok_or_else(|| lease_not_found(lease_id))?;
        check_lease_owner(&existing.lease, lease_id, agent_id, "release")?;
        let seq = self.next_seq();
        guard.release_id(lease_id, seq).ok_or_else(|| lease_not_found(lease_id))
    }

    pub fn renew(&self, lease_id: &str, agent_id: &str, ttl_seconds: Option<u64>, now: DateTime<Utc>) -> LokiroResult<FileLease> {
        let new_expires_at = compute_expires_at(now, ttl_seconds);
        let mut guard = self.write_state()?;
        let entry = guard.leases.get_mut(lease_id).ok_or_else(|| lease_not_found(lease_id))?;
        check_lease_owner(&entry.lease, lease_id, agent_id, "renew")?;
        if LeaseEvaluator::is_expired(&entry.lease, now) {
            return Err(LokiroError::LeaseDenied(format!("lease '{lease_id}' already expired at {}", entry.lease.expires_at)));
        }
        Ok(self.extend_entry(entry, new_expires_at))
    }

    pub fn active_leases(&self, workspace_id: &str, now: DateTime<Utc>) -> LokiroResult<Vec<FileLease>> {
        let guard = self.state.read().map_err(lock_poisoned)?;
        Ok(guard.leases.values().filter(|e| e.lease.workspace_id == workspace_id && !LeaseEvaluator::is_expired(&e.lease, now)).map(|e| e.lease.clone()).collect())
    }
}

fn policy_err<T>(msg: impl Into<String>) -> LokiroResult<T> { Err(LokiroError::PolicyViolation(msg.into())) }
fn lock_poisoned<T>(_: T) -> LokiroError { LokiroError::Internal("lease lock poisoned".into()) }
fn lease_not_found(lease_id: &str) -> LokiroError { LokiroError::NotFound(format!("lease {lease_id}")) }
fn split_segs(s: &str) -> Vec<&str> { s.split('/').collect() }
fn is_universal_glob(normalized: &str) -> bool { matches!(normalized, "*" | "**" | "**/*") }
fn has_glob_wildcard(s: &str) -> bool { s.contains(['*', '?', '[']) }
fn compute_expires_at(now: DateTime<Utc>, ttl: Option<u64>) -> DateTime<Utc> {
    now + Duration::seconds(ttl.unwrap_or(DEFAULT_LEASE_TTL_SECONDS).clamp(1, MAX_LEASE_TTL_SECONDS) as i64)
}
fn same_logical_key(lease: &FileLease, ws: &str, task: &str, agent: &str, glob: &str, exclusive: bool) -> bool {
    lease.workspace_id == ws && lease.task_id == task && lease.agent_id == agent && lease.glob_pattern == glob && lease.exclusive == exclusive
}
fn check_lease_owner(lease: &FileLease, lease_id: &str, agent_id: &str, action: &str) -> LokiroResult<()> {
    if lease.agent_id != agent_id { return policy_err(format!("agent '{agent_id}' cannot {action} lease '{lease_id}' owned by '{}'", lease.agent_id)); }
    Ok(())
}

fn find_conflicts_iter<'a>(
    workspace_id: &str, task_id: &str, agent_id: &str, norm_req: &str,
    exclusive: bool, leases: impl Iterator<Item = &'a FileLease>, now: DateTime<Utc>,
) -> LokiroResult<Vec<&'a FileLease>> {
    let mut conflicts = Vec::new();
    for existing in leases {
        if existing.workspace_id != workspace_id || LeaseEvaluator::is_expired(existing, now)
            || (existing.task_id == task_id && existing.agent_id == agent_id) || (!exclusive && !existing.exclusive)
        { continue; }
        if LeaseEvaluator::patterns_overlap(norm_req, &existing.glob_pattern)? { conflicts.push(existing); }
    }
    Ok(conflicts)
}

fn expand_braces(pattern: &str, max_variants: usize) -> Vec<String> {
    let Some(open) = pattern.find('{') else { return vec![pattern.into()]; };
    let Some(rel_close) = pattern[open..].find('}') else { return vec![pattern.into()]; };
    let (prefix, inner, suffix) = (&pattern[..open], &pattern[open + 1..open + rel_close], &pattern[open + rel_close + 1..]);
    let mut out = Vec::new();
    for choice in inner.split(',') {
        for expanded in expand_braces(&format!("{prefix}{choice}{suffix}"), max_variants) {
            out.push(expanded);
            if out.len() >= max_variants { return out; }
        }
    }
    if out.is_empty() { vec![pattern.into()] } else { out }
}

fn wildcard_dp<T: Copy>(a: &[T], b: &[T], a_star: impl Fn(T) -> bool, b_star: impl Fn(T) -> bool, elem_match: impl Fn(T, T) -> bool) -> bool {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![false; m + 1];
    dp[m] = true;
    for j in (0..m).rev() { dp[j] = b_star(b[j]) && dp[j + 1]; }
    for i in (0..n).rev() {
        let (a_s, mut prev_diag) = (a_star(a[i]), dp[m]);
        dp[m] = a_s && dp[m];
        for j in (0..m).rev() {
            let saved = dp[j];
            dp[j] = if a_s || b_star(b[j]) { saved | dp[j + 1] } else { prev_diag && elem_match(a[i], b[j]) };
            prev_diag = saved;
        }
    }
    dp[0]
}

fn segment_glob_overlaps(a: &str, b: &str) -> bool {
    if a == "*" || b == "*" || a == b || a.contains('[') || b.contains('[') { return true; }
    if !a.contains(['*', '?']) && !b.contains(['*', '?']) { return false; }
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    wildcard_dp(&ac, &bc, |c| c == '*', |c| c == '*', |x, y| x == '?' || y == '?' || x == y)
}

fn segment_covered_by(sub: &str, sup: &str) -> bool {
    if sup == "*" || sub == sup { return true; }
    if has_glob_wildcard(sub) {
        return sup.split_once('*').is_some_and(|(pfx, sfx)| {
            !sfx.contains('*') && !pfx.contains(['?', '[']) && !sfx.contains(['?', '['])
                && sub.starts_with(pfx) && sub.ends_with(sfx) && sub.len() >= pfx.len() + sfx.len()
        });
    }
    Glob::new(sup).is_ok_and(|g| g.compile_matcher().is_match(sub))
}

fn literal_affixes(pattern: &str) -> (&str, &str) {
    let end = pattern.find(['*', '?', '[']).unwrap_or(pattern.len());
    let pfx = if pattern[end..].starts_with("**") { pattern[..end].strip_suffix('/').unwrap_or(&pattern[..end]) } else { &pattern[..end] };
    let sfx = if pattern.contains('[') && !pattern.contains(']') { "" } else { pattern.rfind(['*', '?', '[', ']']).map_or(pattern, |i| &pattern[i + 1..]) };
    (pfx, sfx)
}

fn needs_globset_probe(patterns_a: &[String], patterns_b: &[String]) -> bool {
    let has_wc = |p: &str| (!p.contains('/') && has_glob_wildcard(p)) || p.split('/').any(|s| s != "**" && has_glob_wildcard(s));
    patterns_a.iter().any(|pa| {
        let (a_wc, (a_pfx, a_sfx)) = (has_wc(pa), literal_affixes(pa));
        patterns_b.iter().any(|pb| {
            if !a_wc && !has_wc(pb) { return false; }
            let (b_pfx, b_sfx) = literal_affixes(pb);
            (a_pfx.starts_with(b_pfx) || b_pfx.starts_with(a_pfx)) && (a_sfx.ends_with(b_sfx) || b_sfx.ends_with(a_sfx))
        })
    })
}

fn globset_probe_overlap(patterns_a: &[String], patterns_b: &[String]) -> LokiroResult<bool> {
    let build = |pats: &[String]| -> LokiroResult<GlobSet> {
        let mut b = GlobSetBuilder::new();
        for p in pats { b.add(Glob::new(p).map_err(|e| LokiroError::Validation(format!("invalid glob '{p}': {e}")))?); }
        b.build().map_err(|e| LokiroError::Validation(format!("failed to compile globset: {e}")))
    };
    let (set_a, set_b) = (build(patterns_a)?, build(patterns_b)?);
    let hits = |set: &GlobSet, pats: &[String]| pats.iter().map(String::as_str).flat_map(make_probes).any(|pr| set.is_match(pr));
    Ok(hits(&set_a, patterns_b) || hits(&set_b, patterns_a))
}

fn make_probes(pattern: &str) -> Vec<String> {
    let segs = split_segs(pattern);
    let p1 = segs.iter().map(|&s| if s == "**" { "__probe_dir__/__probe_sub__".into() } else { instantiate_segment_probe(s) }).collect::<Vec<_>>().join("/");
    let p0 = segs.iter().filter(|&&s| s != "**").map(|&s| instantiate_segment_probe(s)).collect::<Vec<_>>().join("/");
    if !p0.is_empty() && p0 != p1 { vec![p1, p0] } else { vec![p1] }
}

fn instantiate_segment_probe(seg: &str) -> String {
    let (mut out, mut chars) = (String::with_capacity(seg.len()), seg.chars());
    while let Some(c) = chars.next() {
        match c {
            '*' => out.push_str("__probe__"),
            '?' => out.push('x'),
            '[' => out.push(chars.by_ref().take_while(|&nc| nc != ']').find(|&ch| !matches!(ch, '!' | '^' | '-')).unwrap_or('a')),
            other => out.push(other),
        }
    }
    if out.is_empty() { "__probe__".into() } else { out }
}
