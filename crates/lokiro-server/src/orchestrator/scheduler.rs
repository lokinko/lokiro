//! Priority-tier ordering helpers, 5-field UTC cron/interval/once schedule evaluation,
//! encapsulated schedule persistence, and the durable background scheduled-task engine.
//!
//! All priority-tier parsing, schedule validation/next-run calculation, and `TaskNode.metadata["schedule"]`
//! persistence live behind clean helpers here so parent roll-up can seamlessly swap to
//! `lokiro-core`/`lokiro-store` schedule repositories once parallel branches merge.

use std::cmp::Ordering;

use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use lokiro_core::{
    CompileOptions, DiagnosticSeverity, LokiroError, LokiroResult, RunMode, RunStatus, TaskNode,
    TaskStatus, compile_workflow_with_docs,
};
use lokiro_store::{RunDispatchMode, RunRuntimeState, StartRunOptions, Store, TaskUpdatePatch};

use super::*;

// =============================================================================
// Canonical Priority Tiers (P0 > P1 > P2 > P3)
// =============================================================================

/// Canonical priority tier aligned with numeric `TaskNode.priority: i32` descending order.
///
/// - `P0` (Urgent/紧急): weight `100` (bucket `priority >= 90`)
/// - `P1` (High/高): weight `70` (bucket `60..=89`)
/// - `P2` (Medium/中, UI default): weight `40` (bucket `30..=59`)
/// - `P3` (Low/低): weight `10` (bucket `< 30`; legacy default `0` maps to `P3`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PriorityLevel {
    P0,
    P1,
    P2,
    P3,
}

impl PriorityLevel {
    /// Canonical integer weight for this priority tier.
    pub const fn weight(self) -> i32 {
        match self {
            Self::P0 => 100,
            Self::P1 => 70,
            Self::P2 => 40,
            Self::P3 => 10,
        }
    }

    /// Canonical string representation (`"P0"`..`"P3"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "P0",
            Self::P1 => "P1",
            Self::P2 => "P2",
            Self::P3 => "P3",
        }
    }

    /// Maps a numeric `TaskNode.priority` to its canonical priority bucket.
    pub const fn from_priority(priority: i32) -> Self {
        if priority >= 90 {
            Self::P0
        } else if priority >= 60 {
            Self::P1
        } else if priority >= 30 {
            Self::P2
        } else {
            Self::P3
        }
    }

    /// Parses `"P0"`, `"P1"`, `"P2"`, or `"P3"` (case-insensitive, trimmed).
    pub fn parse(raw: &str) -> LokiroResult<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "P0" => Ok(Self::P0),
            "P1" => Ok(Self::P1),
            "P2" => Ok(Self::P2),
            "P3" => Ok(Self::P3),
            other => Err(LokiroError::Validation(format!(
                "invalid priority_level '{other}'; expected one of P0, P1, P2, P3"
            ))),
        }
    }
}

/// Resolves the canonical [`PriorityLevel`] for a task, honoring `metadata["priority_level"]`
/// when present and valid, and falling back to `PriorityLevel::from_priority(task.priority)`.
pub fn task_priority_level(task: &TaskNode) -> PriorityLevel {
    task.metadata
        .get("priority_level")
        .and_then(Value::as_str)
        .and_then(|s| PriorityLevel::parse(s).ok())
        .unwrap_or_else(|| PriorityLevel::from_priority(task.priority))
}

/// Returns the effective numeric priority weight used for scheduling and dispatch ordering.
///
/// When `metadata["priority_level"]` is present and matches `task.priority`'s tier bucket,
/// preserves the fine-grained `task.priority` value; if they disagree (for example when only
/// `metadata["priority_level"]` was set on a default-priority task), returns the tier's
/// canonical weight (`100` / `70` / `40` / `10`).
pub fn effective_task_priority(task: &TaskNode) -> i32 {
    if let Some(meta_level) = task
        .metadata
        .get("priority_level")
        .and_then(Value::as_str)
        .and_then(|s| PriorityLevel::parse(s).ok())
    {
        if PriorityLevel::from_priority(task.priority) == meta_level {
            task.priority
        } else {
            meta_level.weight()
        }
    } else {
        task.priority
    }
}

/// Canonical dispatch comparator for tasks:
/// effective priority DESC (`P0 > P1 > P2 > P3`), then `created_at ASC`, then `id ASC`.
pub fn compare_tasks_by_priority(a: &TaskNode, b: &TaskNode) -> Ordering {
    effective_task_priority(b)
        .cmp(&effective_task_priority(a))
        .then_with(|| a.created_at.cmp(&b.created_at))
        .then_with(|| a.id.cmp(&b.id))
}

/// Resolves numeric `priority` and synchronized `metadata["priority_level"]` for task creation.
///
/// Legacy callers that omit both `priority` and `priority_level` (and have no `priority_level`
/// in `metadata`) keep `priority = 0` and untouched `metadata` so existing integer tests remain
/// 100% compatible.
pub fn resolve_create_task_priority(
    req_priority: Option<i32>,
    req_priority_level: Option<&str>,
    req_metadata: Option<Value>,
) -> LokiroResult<(i32, Value)> {
    let mut meta = req_metadata.unwrap_or_else(|| json!({}));
    let explicit_level = match req_priority_level {
        Some(raw) => Some(PriorityLevel::parse(raw)?),
        None => None,
    };
    let meta_level = match meta.get("priority_level") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(PriorityLevel::parse(s)?),
        Some(Value::Null) | None => None,
        Some(_) => {
            return Err(LokiroError::Validation(
                "metadata.priority_level must be a string (P0, P1, P2, or P3)".to_string(),
            ));
        }
    };

    let target_level = explicit_level.or(meta_level);
    let (priority, sync_level) = match (req_priority, target_level) {
        (Some(p), Some(lvl)) => {
            let effective = if PriorityLevel::from_priority(p) == lvl { p } else { lvl.weight() };
            (effective, Some(lvl))
        }
        (None, Some(lvl)) => (lvl.weight(), Some(lvl)),
        (Some(p), None) => (p, Some(PriorityLevel::from_priority(p))),
        (None, None) => (0, None),
    };

    if let Some(lvl) = sync_level {
        set_metadata_priority_level(&mut meta, lvl);
    }

    Ok((priority, meta))
}

/// Resolves numeric `priority` and synchronized `metadata["priority_level"]` for subtask creation.
pub fn resolve_create_subtask_priority(
    parent: &TaskNode,
    req_priority: Option<i32>,
    req_priority_level: Option<&str>,
    req_metadata: Option<Value>,
) -> LokiroResult<(Option<i32>, Option<Value>)> {
    let explicit_level = match req_priority_level {
        Some(raw) => Some(PriorityLevel::parse(raw)?),
        None => None,
    };
    let meta_level = match req_metadata.as_ref().and_then(|m| m.get("priority_level")) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(PriorityLevel::parse(s)?),
        Some(Value::Null) | None => None,
        Some(_) => {
            return Err(LokiroError::Validation(
                "metadata.priority_level must be a string (P0, P1, P2, or P3)".to_string(),
            ));
        }
    };

    let target_level = explicit_level.or(meta_level);
    match (req_priority, target_level) {
        (Some(p), Some(lvl)) => {
            let effective = if PriorityLevel::from_priority(p) == lvl { p } else { lvl.weight() };
            let mut meta = req_metadata.unwrap_or_else(|| json!({}));
            set_metadata_priority_level(&mut meta, lvl);
            Ok((Some(effective), Some(meta)))
        }
        (None, Some(lvl)) => {
            let mut meta = req_metadata.unwrap_or_else(|| json!({}));
            set_metadata_priority_level(&mut meta, lvl);
            Ok((Some(lvl.weight()), Some(meta)))
        }
        (Some(p), None) => {
            let lvl = PriorityLevel::from_priority(p);
            let mut meta = req_metadata.unwrap_or_else(|| json!({}));
            set_metadata_priority_level(&mut meta, lvl);
            Ok((Some(p), Some(meta)))
        }
        (None, None) => {
            // Inherit parent's priority_level if parent explicitly carries one.
            if let Some(parent_lvl) = parent
                .metadata
                .get("priority_level")
                .and_then(Value::as_str)
                .and_then(|s| PriorityLevel::parse(s).ok())
            {
                let mut meta = req_metadata.unwrap_or_else(|| json!({}));
                set_metadata_priority_level(&mut meta, parent_lvl);
                Ok((Some(effective_task_priority(parent)), Some(meta)))
            } else {
                Ok((None, req_metadata))
            }
        }
    }
}

/// Resolves patched `priority` and merged `metadata["priority_level"]` for task updates.
pub fn resolve_update_task_priority(
    existing: Option<&TaskNode>,
    req_priority: Option<i32>,
    req_priority_level: Option<&str>,
    req_metadata: Option<Value>,
) -> LokiroResult<(Option<i32>, Option<Value>)> {
    let explicit_level = match req_priority_level {
        Some(raw) => Some(PriorityLevel::parse(raw)?),
        None => None,
    };
    let meta_level = match req_metadata.as_ref().and_then(|m| m.get("priority_level")) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(PriorityLevel::parse(s)?),
        Some(Value::Null) | None => None,
        Some(_) => {
            return Err(LokiroError::Validation(
                "metadata.priority_level must be a string (P0, P1, P2, or P3)".to_string(),
            ));
        }
    };

    let target_level = explicit_level.or(meta_level);
    match (req_priority, target_level) {
        (Some(p), Some(lvl)) => {
            let effective = if PriorityLevel::from_priority(p) == lvl { p } else { lvl.weight() };
            let mut meta = req_metadata.unwrap_or_else(|| {
                existing.map(|t| t.metadata.clone()).unwrap_or_else(|| json!({}))
            });
            set_metadata_priority_level(&mut meta, lvl);
            Ok((Some(effective), Some(meta)))
        }
        (None, Some(lvl)) => {
            let mut meta = req_metadata.unwrap_or_else(|| {
                existing.map(|t| t.metadata.clone()).unwrap_or_else(|| json!({}))
            });
            set_metadata_priority_level(&mut meta, lvl);
            let next_priority = if explicit_level.is_some() {
                Some(lvl.weight())
            } else if let Some(t) = existing {
                (PriorityLevel::from_priority(t.priority) != lvl).then_some(lvl.weight())
            } else {
                Some(lvl.weight())
            };
            Ok((next_priority, Some(meta)))
        }
        (Some(p), None) => {
            let lvl = PriorityLevel::from_priority(p);
            let mut meta = req_metadata.unwrap_or_else(|| {
                existing.map(|t| t.metadata.clone()).unwrap_or_else(|| json!({}))
            });
            set_metadata_priority_level(&mut meta, lvl);
            Ok((Some(p), Some(meta)))
        }
        (None, None) => Ok((None, req_metadata)),
    }
}

fn set_metadata_priority_level(meta: &mut Value, level: PriorityLevel) {
    if !meta.is_object() {
        *meta = json!({});
    }
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("priority_level".to_string(), json!(level.as_str()));
    }
}

// =============================================================================
// Canonical Schedule Contract & 5-Field UTC Cron Engine
// =============================================================================

/// Minimum interval (in seconds) permitted for `interval` schedules.
pub const MIN_SCHEDULE_INTERVAL_SECONDS: u64 = 30;

/// Default number of preview fire timestamps returned by `/api/v1/schedules/validate`.
pub const DEFAULT_VALIDATE_PREVIEW_COUNT: usize = 5;

fn default_true() -> bool { true }
fn default_utc_timezone() -> String { "UTC".to_string() }

/// Deserializes `Option<DateTime<Utc>>`, accepting `null` or empty/whitespace strings as `None`.
pub fn deserialize_optional_datetime<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(None),
        Some(s) => DateTime::parse_from_rfc3339(s.trim())
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .map_err(serde::de::Error::custom),
    }
}

/// Recurrence kind of a task or To-Do List schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleKind {
    Once,
    Interval,
    Cron,
}

/// Dispatch engine mode when a schedule triggers a workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleDispatchMode {
    #[default]
    Live,
    Mock,
}

/// Most recent execution outcome of a schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleLastStatus {
    #[default]
    Idle,
    Triggered,
    SkippedBusy,
    Completed,
    Failed,
}

/// Canonical schedule JSON object persisted on `TaskNode.metadata["schedule"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSchedule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub kind: ScheduleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_optional_datetime")]
    pub run_at: Option<DateTime<Utc>>,
    #[serde(default = "default_utc_timezone")]
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_mode: Option<RunMode>,
    #[serde(default)]
    pub dispatch_mode: ScheduleDispatchMode,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_optional_datetime")]
    pub next_run_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_optional_datetime")]
    pub last_run_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_id: Option<String>,
    #[serde(default)]
    pub last_status: ScheduleLastStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub run_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
}

/// Workspace schedule list & upsert response entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTaskItem {
    pub task_id: String,
    pub workspace_id: String,
    pub title: String,
    pub status: TaskStatus,
    pub priority: i32,
    pub priority_level: PriorityLevel,
    pub schedule: TaskSchedule,
}

/// Input specification for creating, updating, or validating a schedule.
#[derive(Debug, Clone)]
pub struct ScheduleSpecInput {
    pub enabled: bool,
    pub kind: ScheduleKind,
    pub cron_expr: Option<String>,
    pub interval_seconds: Option<u64>,
    pub run_at: Option<DateTime<Utc>>,
    pub timezone: Option<String>,
    pub run_mode: Option<RunMode>,
    pub dispatch_mode: Option<ScheduleDispatchMode>,
    pub max_runs: Option<u64>,
    pub reset_stats: bool,
}

/// Result returned by [`validate_schedule_spec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleValidationResult {
    pub valid: bool,
    pub timezone: String,
    pub next_runs: Vec<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Parsed 5-field UTC cron expression (`min hour dom month dow`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCron {
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days_of_month: Vec<u32>,
    months: Vec<u32>,
    days_of_week: Vec<u32>,
    dom_restricted: bool,
    dow_restricted: bool,
}

fn normalize_timezone(raw: Option<&str>) -> LokiroResult<String> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("utc")
        || trimmed.eq_ignore_ascii_case("etc/utc")
        || trimmed.eq_ignore_ascii_case("z")
    {
        Ok("UTC".to_string())
    } else {
        Err(LokiroError::Validation(format!(
            "unsupported schedule timezone '{trimmed}'; only 'UTC' is supported"
        )))
    }
}

fn parse_cron_field(raw: &str, min: u32, max: u32, is_dow: bool, field_name: &str) -> LokiroResult<Vec<u32>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(LokiroError::Validation(format!("empty cron {field_name} field")));
    }

    let mut values: BTreeSet<u32> = BTreeSet::new();
    for segment in trimmed.split(',') {
        if segment.is_empty() {
            return Err(LokiroError::Validation(format!(
                "invalid empty list segment in cron {field_name} field '{trimmed}'"
            )));
        }

        let mut slash_parts = segment.split('/');
        let base = slash_parts.next().unwrap_or("");
        let step_opt = slash_parts.next();
        if slash_parts.next().is_some() {
            return Err(LokiroError::Validation(format!(
                "invalid cron step syntax '{segment}' in {field_name} field"
            )));
        }

        let step: u32 = match step_opt {
            None => 1,
            Some(s) => {
                let parsed = s.parse::<u32>().map_err(|_| {
                    LokiroError::Validation(format!(
                        "invalid cron step '{s}' in {field_name} field"
                    ))
                })?;
                if parsed == 0 {
                    return Err(LokiroError::Validation(format!(
                        "cron step must be >= 1 in {field_name} field"
                    )));
                }
                parsed
            }
        };

        let parse_val = |tok: &str| -> LokiroResult<u32> {
            let v = tok.parse::<u32>().map_err(|_| {
                LokiroError::Validation(format!(
                    "invalid cron value '{tok}' in {field_name} field"
                ))
            })?;
            if v < min || v > max {
                return Err(LokiroError::Validation(format!(
                    "cron value {v} out of range {min}..={max} in {field_name} field"
                )));
            }
            Ok(v)
        };

        let mut insert_val = |v: u32| {
            let normalized = if is_dow && v == 7 { 0 } else { v };
            values.insert(normalized);
        };

        if base == "*" {
            let range_end = if is_dow { 6 } else { max };
            let mut cur = min;
            while cur <= range_end {
                insert_val(cur);
                cur = cur.saturating_add(step);
            }
        } else if let Some((start_str, end_str)) = base.split_once('-') {
            if end_str.contains('-') {
                return Err(LokiroError::Validation(format!(
                    "invalid cron range '{base}' in {field_name} field"
                )));
            }
            let start = parse_val(start_str)?;
            let end = parse_val(end_str)?;
            if start > end {
                return Err(LokiroError::Validation(format!(
                    "cron range start {start} exceeds end {end} in {field_name} field"
                )));
            }
            let mut cur = start;
            while cur <= end {
                insert_val(cur);
                cur = cur.saturating_add(step);
            }
        } else {
            let start = parse_val(base)?;
            if step_opt.is_some() {
                let range_end = if is_dow && start < 7 { 6 } else { max };
                let mut cur = start;
                while cur <= range_end {
                    insert_val(cur);
                    cur = cur.saturating_add(step);
                }
            } else {
                insert_val(start);
            }
        }
    }

    if values.is_empty() {
        return Err(LokiroError::Validation(format!(
            "cron {field_name} field '{trimmed}' matched no values"
        )));
    }
    Ok(values.into_iter().collect())
}

/// Parses and validates a 5-field UTC cron expression (`min hour dom month dow`).
///
/// Supports `*`, `*/n`, `a-b`, `a-b/n`, lists `a,b,c`, and day-of-week `0` or `7` for Sunday.
pub fn parse_cron_expr(expr: &str) -> LokiroResult<ParsedCron> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(LokiroError::Validation(format!(
            "cron_expr must have exactly 5 whitespace-separated fields (min hour dom month dow), got {}",
            fields.len()
        )));
    }

    let minutes = parse_cron_field(fields[0], 0, 59, false, "minute")?;
    let hours = parse_cron_field(fields[1], 0, 23, false, "hour")?;
    let days_of_month = parse_cron_field(fields[2], 1, 31, false, "day-of-month")?;
    let months = parse_cron_field(fields[3], 1, 12, false, "month")?;
    let days_of_week = parse_cron_field(fields[4], 0, 7, true, "day-of-week")?;

    let dom_restricted = fields[2] != "*";
    let dow_restricted = fields[4] != "*";

    Ok(ParsedCron {
        minutes,
        hours,
        days_of_month,
        months,
        days_of_week,
        dom_restricted,
        dow_restricted,
    })
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("valid year/month");
    let next = NaiveDate::from_ymd_opt(next_year, next_month, 1).expect("valid next year/month");
    (next - first).num_days() as u32
}

impl ParsedCron {
    fn day_matches(&self, year: i32, month: u32, day: u32) -> bool {
        let Some(date) = NaiveDate::from_ymd_opt(year, month, day) else {
            return false;
        };
        let dom_ok = self.days_of_month.binary_search(&day).is_ok();
        let dow = date.weekday().num_days_from_sunday();
        let dow_ok = self.days_of_week.binary_search(&dow).is_ok();
        if self.dom_restricted && self.dow_restricted {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }
}

/// Computes the next UTC fire timestamp strictly greater than `after` for a parsed 5-field cron.
pub fn next_cron_after(cron: &ParsedCron, after: DateTime<Utc>) -> LokiroResult<DateTime<Utc>> {
    // Truncate to minute precision and advance by 1 minute so the candidate is strictly > after.
    let base_secs = after.timestamp();
    let truncated_secs = base_secs - base_secs.rem_euclid(60);
    let start = DateTime::<Utc>::from_timestamp(truncated_secs + 60, 0)
        .ok_or_else(|| LokiroError::Validation("reference timestamp out of range".to_string()))?;

    let mut year = start.year();
    let mut month = start.month();
    let mut day = start.day();
    let mut hour = start.hour();
    let mut minute = start.minute();

    let max_year = year + 8;

    loop {
        if year > max_year {
            return Err(LokiroError::Validation(
                "cron_expr matches no valid UTC date within the next 8 years".to_string(),
            ));
        }

        // 1. Match month
        if cron.months.binary_search(&month).is_err() {
            if let Some(&next_m) = cron.months.iter().find(|&&m| m > month) {
                month = next_m;
            } else {
                year += 1;
                month = cron.months[0];
            }
            day = 1;
            hour = 0;
            minute = 0;
            continue;
        }

        // 2. Match day within month
        let max_day = days_in_month(year, month);
        if day > max_day || !cron.day_matches(year, month, day) {
            day += 1;
            hour = 0;
            minute = 0;
            if day > max_day {
                month += 1;
                day = 1;
                if month > 12 {
                    year += 1;
                    month = 1;
                }
            }
            continue;
        }

        // 3. Match hour
        if cron.hours.binary_search(&hour).is_err() {
            if let Some(&next_h) = cron.hours.iter().find(|&&h| h > hour) {
                hour = next_h;
                minute = 0;
            } else {
                day += 1;
                hour = 0;
                minute = 0;
                if day > max_day {
                    month += 1;
                    day = 1;
                    if month > 12 {
                        year += 1;
                        month = 1;
                    }
                }
            }
            continue;
        }

        // 4. Match minute
        if cron.minutes.binary_search(&minute).is_err() {
            if let Some(&next_min) = cron.minutes.iter().find(|&&m| m > minute) {
                minute = next_min;
            } else {
                hour += 1;
                minute = 0;
                if hour > 23 {
                    day += 1;
                    hour = 0;
                    if day > max_day {
                        month += 1;
                        day = 1;
                        if month > 12 {
                            year += 1;
                            month = 1;
                        }
                    }
                }
            }
            continue;
        }

        let ndt = NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|d| d.and_hms_opt(hour, minute, 0))
            .ok_or_else(|| LokiroError::Internal("failed to construct cron UTC datetime".to_string()))?;
        return Ok(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
    }
}

/// Validates a schedule specification and previews up to `preview_count` next UTC fire timestamps.
pub fn validate_schedule_spec(
    kind: ScheduleKind,
    cron_expr: Option<&str>,
    interval_seconds: Option<u64>,
    run_at: Option<DateTime<Utc>>,
    timezone: Option<&str>,
    max_runs: Option<u64>,
    reference: DateTime<Utc>,
    preview_count: usize,
) -> LokiroResult<(String, Vec<DateTime<Utc>>)> {
    let tz = normalize_timezone(timezone)?;
    if let Some(m) = max_runs
        && m == 0
    {
        return Err(LokiroError::Validation("max_runs must be >= 1".to_string()));
    }

    let capped_count = preview_count.clamp(1, 20);
    let target_count = match max_runs {
        Some(m) => capped_count.min(m as usize).max(1),
        None => capped_count,
    };

    match kind {
        ScheduleKind::Once => {
            let dt = run_at.ok_or_else(|| {
                LokiroError::Validation("schedule kind 'once' requires 'run_at' (RFC3339 UTC)".to_string())
            })?;
            Ok((tz, vec![dt]))
        }
        ScheduleKind::Interval => {
            let secs = interval_seconds.ok_or_else(|| {
                LokiroError::Validation("schedule kind 'interval' requires 'interval_seconds'".to_string())
            })?;
            if secs < MIN_SCHEDULE_INTERVAL_SECONDS {
                return Err(LokiroError::Validation(format!(
                    "interval_seconds must be >= {MIN_SCHEDULE_INTERVAL_SECONDS}, got {secs}"
                )));
            }
            let step = ChronoDuration::seconds(secs.min(i64::MAX as u64) as i64);
            let mut cursor = reference;
            let mut runs = Vec::with_capacity(target_count);
            for _ in 0..target_count {
                cursor += step;
                runs.push(cursor);
            }
            Ok((tz, runs))
        }
        ScheduleKind::Cron => {
            let expr = cron_expr
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    LokiroError::Validation("schedule kind 'cron' requires non-empty 'cron_expr'".to_string())
                })?;
            let parsed = parse_cron_expr(expr)?;
            let mut cursor = reference;
            let mut runs = Vec::with_capacity(target_count);
            for _ in 0..target_count {
                let next_dt = next_cron_after(&parsed, cursor)?;
                runs.push(next_dt);
                cursor = next_dt;
            }
            Ok((tz, runs))
        }
    }
}

/// Computes the next fire timestamp for an existing [`TaskSchedule`] relative to `reference`.
/// Returns `Ok(None)` when disabled or when `max_runs` has already been reached.
pub fn compute_next_run_at(schedule: &TaskSchedule, reference: DateTime<Utc>) -> LokiroResult<Option<DateTime<Utc>>> {
    if !schedule.enabled {
        return Ok(None);
    }
    if schedule.max_runs.is_some_and(|m| schedule.run_count >= m) {
        return Ok(None);
    }
    match schedule.kind {
        ScheduleKind::Once => Ok(schedule.run_at),
        ScheduleKind::Interval => {
            let secs = schedule.interval_seconds.ok_or_else(|| {
                LokiroError::Validation("interval schedule missing interval_seconds".to_string())
            })?;
            if secs < MIN_SCHEDULE_INTERVAL_SECONDS {
                return Err(LokiroError::Validation(format!(
                    "interval_seconds must be >= {MIN_SCHEDULE_INTERVAL_SECONDS}"
                )));
            }
            Ok(Some(reference + ChronoDuration::seconds(secs.min(i64::MAX as u64) as i64)))
        }
        ScheduleKind::Cron => {
            let expr = schedule
                .cron_expr
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    LokiroError::Validation("cron schedule missing cron_expr".to_string())
                })?;
            let parsed = parse_cron_expr(expr)?;
            Ok(Some(next_cron_after(&parsed, reference)?))
        }
    }
}

// =============================================================================
// Encapsulated Schedule Persistence (TaskNode.metadata["schedule"])
// =============================================================================

/// Extracts a [`TaskSchedule`] from `task.metadata["schedule"]` if present and valid.
pub fn read_task_schedule(task: &TaskNode) -> Option<TaskSchedule> {
    let raw = task.metadata.get("schedule")?;
    if raw.is_null() {
        return None;
    }
    serde_json::from_value::<TaskSchedule>(raw.clone()).ok()
}

/// Persists (or removes when `schedule` is `None`) `metadata["schedule"]` on `task_id`
/// using optimistic version retries so concurrent unrelated metadata writes are preserved.
pub async fn save_task_schedule(
    store: &Store,
    task_id: &str,
    schedule: Option<&TaskSchedule>,
) -> LokiroResult<TaskNode> {
    let mut last_err: Option<LokiroError> = None;
    for _ in 0..4 {
        let task = store.get_task(task_id).await?;
        let mut map = match task.metadata {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        match schedule {
            Some(sched) => {
                let val = serde_json::to_value(sched)
                    .map_err(|e| LokiroError::Internal(format!("failed to serialize schedule: {e}")))?;
                map.insert("schedule".to_string(), val);
            }
            None => {
                map.remove("schedule");
            }
        }
        match store
            .update_task(
                task_id,
                TaskUpdatePatch {
                    metadata: Some(Value::Object(map)),
                    expected_version: Some(task.version),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(updated) => return Ok(updated),
            Err(LokiroError::Conflict(msg)) => {
                last_err = Some(LokiroError::Conflict(msg));
            }
            Err(other) => return Err(other),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        LokiroError::Conflict(format!("concurrent modification while updating schedule on task '{task_id}'"))
    }))
}

fn compare_scheduled_entries(
    task_a: &TaskNode,
    sched_a: &TaskSchedule,
    task_b: &TaskNode,
    sched_b: &TaskSchedule,
) -> Ordering {
    effective_task_priority(task_b)
        .cmp(&effective_task_priority(task_a))
        .then_with(|| sched_a.next_run_at.is_none().cmp(&sched_b.next_run_at.is_none()))
        .then_with(|| sched_a.next_run_at.cmp(&sched_b.next_run_at))
        .then_with(|| task_a.created_at.cmp(&task_b.created_at))
        .then_with(|| task_a.id.cmp(&task_b.id))
}

/// Lists scheduled tasks in `workspace_id`, sorted strictly by effective priority DESC,
/// `next_run_at ASC`, `created_at ASC`, `task_id ASC`.
pub async fn list_workspace_scheduled_tasks(
    store: &Store,
    workspace_id: &str,
    enabled_only: bool,
) -> LokiroResult<Vec<ScheduledTaskItem>> {
    let tasks = store.list_tasks(workspace_id, None).await?;
    let mut entries: Vec<(TaskNode, TaskSchedule)> = tasks
        .into_iter()
        .filter_map(|task| {
            let sched = read_task_schedule(&task)?;
            if enabled_only && !sched.enabled {
                return None;
            }
            Some((task, sched))
        })
        .collect();

    entries.sort_by(|(ta, sa), (tb, sb)| compare_scheduled_entries(ta, sa, tb, sb));

    Ok(entries
        .into_iter()
        .map(|(task, schedule)| {
            let priority_level = task_priority_level(&task);
            ScheduledTaskItem {
                task_id: task.id,
                workspace_id: task.workspace_id,
                title: task.title,
                status: task.status,
                priority: task.priority,
                priority_level,
                schedule,
            }
        })
        .collect())
}

/// Collects all enabled due schedules (`next_run_at <= now`) across all workspaces,
/// sorted strictly by effective priority DESC (`P0 > P1 > P2 > P3`), then `next_run_at ASC`,
/// `created_at ASC`, `task_id ASC`.
pub async fn list_due_scheduled_tasks_all_workspaces(
    store: &Store,
    now: DateTime<Utc>,
) -> LokiroResult<Vec<(TaskNode, TaskSchedule)>> {
    let workspaces = store.list_workspaces().await?;
    let mut due = Vec::new();
    for ws in workspaces {
        let tasks = store.list_tasks(&ws.id, None).await?;
        for task in tasks {
            let Some(sched) = read_task_schedule(&task) else { continue; };
            if !sched.enabled {
                continue;
            }
            let Some(next_at) = sched.next_run_at else { continue; };
            if next_at <= now {
                due.push((task, sched));
            }
        }
    }
    due.sort_by(|(ta, sa), (tb, sb)| compare_scheduled_entries(ta, sa, tb, sb));
    Ok(due)
}

/// Creates or updates a schedule on `task_id`, computes `next_run_at`, persists it, and
/// emits the `task.schedule_updated` audit event.
pub async fn upsert_task_schedule(
    state: &AppState,
    task_id: &str,
    input: ScheduleSpecInput,
    actor: &str,
    now: DateTime<Utc>,
) -> LokiroResult<ScheduledTaskItem> {
    let task = state.store.get_task(task_id).await?;
    let ws = state.store.get_workspace(&task.workspace_id).await?;
    let existing = read_task_schedule(&task);

    let clean_cron = input
        .cron_expr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let (cron_expr, interval_seconds, run_at) = match input.kind {
        ScheduleKind::Once => (None, None, input.run_at),
        ScheduleKind::Interval => (None, input.interval_seconds, None),
        ScheduleKind::Cron => (clean_cron, None, None),
    };

    let (timezone, preview_runs) = validate_schedule_spec(
        input.kind,
        cron_expr.as_deref(),
        interval_seconds,
        run_at,
        input.timezone.as_deref(),
        input.max_runs,
        now,
        1,
    )?;

    let existing_completed = existing
        .as_ref()
        .is_some_and(|s| s.last_status == ScheduleLastStatus::Completed && !s.enabled);
    let reset_stats = input.reset_stats || (input.enabled && existing_completed);

    let (last_run_at, last_run_id, last_status, last_error, run_count) = if reset_stats {
        (None, None, ScheduleLastStatus::Idle, None, 0)
    } else if let Some(ref prev) = existing {
        (
            prev.last_run_at,
            prev.last_run_id.clone(),
            prev.last_status,
            prev.last_error.clone(),
            prev.run_count,
        )
    } else {
        (None, None, ScheduleLastStatus::Idle, None, 0)
    };

    let run_mode = Some(
        input
            .run_mode
            .or_else(|| existing.as_ref().and_then(|s| s.run_mode))
            .unwrap_or(ws.default_run_mode),
    );
    let dispatch_mode = input
        .dispatch_mode
        .or_else(|| existing.as_ref().map(|s| s.dispatch_mode))
        .unwrap_or(ScheduleDispatchMode::Live);

    let max_reached = input.max_runs.is_some_and(|m| run_count >= m);
    let next_run_at = if input.enabled && !max_reached {
        preview_runs.first().copied()
    } else {
        None
    };

    let schedule = TaskSchedule {
        enabled: input.enabled && !max_reached,
        kind: input.kind,
        cron_expr,
        interval_seconds,
        run_at,
        timezone,
        run_mode,
        dispatch_mode,
        next_run_at,
        last_run_at,
        last_run_id,
        last_status,
        last_error,
        run_count,
        max_runs: input.max_runs,
    };

    let updated = save_task_schedule(&state.store, task_id, Some(&schedule)).await?;
    let priority_level = task_priority_level(&updated);

    let _ = state
        .store
        .append_audit_event(
            &updated.workspace_id,
            None,
            Some(&updated.id),
            None,
            "task.schedule_updated",
            actor,
            json!({
                "action": "upserted",
                "priority": effective_task_priority(&updated),
                "priority_level": priority_level,
                "schedule": &schedule,
            }),
        )
        .await;

    Ok(ScheduledTaskItem {
        task_id: updated.id,
        workspace_id: updated.workspace_id,
        title: updated.title,
        status: updated.status,
        priority: updated.priority,
        priority_level,
        schedule,
    })
}

/// Removes a task's schedule from metadata and emits `task.schedule_updated`.
pub async fn delete_task_schedule(
    state: &AppState,
    task_id: &str,
    actor: &str,
) -> LokiroResult<()> {
    let updated = save_task_schedule(&state.store, task_id, None).await?;
    let _ = state
        .store
        .append_audit_event(
            &updated.workspace_id,
            None,
            Some(&updated.id),
            None,
            "task.schedule_updated",
            actor,
            json!({
                "action": "deleted",
                "schedule": Value::Null,
            }),
        )
        .await;
    Ok(())
}

// =============================================================================
// Durable Scheduled-Task Runner & Trigger Execution
// =============================================================================

/// Summary returned by [`run_due_schedules_tick`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleTickReport {
    pub due_count: usize,
    pub triggered: usize,
    pub skipped_busy: usize,
    pub failed: usize,
    pub triggered_task_ids: Vec<String>,
    pub triggered_run_ids: Vec<String>,
    pub skipped_task_ids: Vec<String>,
    pub failed_task_ids: Vec<String>,
}

/// Result returned when triggering a scheduled task immediately via [`trigger_scheduled_task_now`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerScheduleOutcome {
    pub task_id: String,
    pub workspace_id: String,
    pub run_id: String,
    pub schedule: TaskSchedule,
}

struct ScheduledTaskGuard {
    state: AppState,
    task_id: String,
}

impl Drop for ScheduledTaskGuard {
    fn drop(&mut self) {
        let state = self.state.clone();
        let task_id = self.task_id.clone();
        if let Ok(mut guard) = state.in_flight_scheduled_tasks.try_lock() {
            guard.remove(&task_id);
        } else {
            tokio::spawn(async move {
                state.end_scheduled_task(&task_id).await;
            });
        }
    }
}

async fn find_busy_reason(state: &AppState, task: &TaskNode) -> Option<(String, Option<String>)> {
    if matches!(task.status, TaskStatus::Claimed | TaskStatus::Running | TaskStatus::InReview) {
        return Some((format!("task status is '{}'", task.status.as_str()), None));
    }

    {
        let in_flight = state.in_flight_steps.lock().await;
        if let Some((rid, _)) = in_flight.iter().find(|(_, tid)| tid == &task.id) {
            return Some((format!("task has in-flight step in run '{rid}'"), Some(rid.clone())));
        }
    }

    if let Ok(runs) = state.store.list_runs(&task.workspace_id).await {
        for run in runs {
            if !matches!(run.status, RunStatus::Running | RunStatus::WaitingApproval) {
                continue;
            }
            let in_plan = run.compiled_plan.entry_task_ids.iter().any(|id| id == &task.id)
                || run.compiled_plan.included_task_ids.iter().any(|id| id == &task.id);
            if in_plan {
                return Some((
                    format!("task belongs to active run '{}' ({})", run.id, run.status.as_str()),
                    Some(run.id),
                ));
            }
            if let Ok(steps) = state.store.list_run_steps(&run.id).await
                && steps.iter().any(|s| s.task_id == task.id)
            {
                return Some((
                    format!("task has step in active run '{}' ({})", run.id, run.status.as_str()),
                    Some(run.id),
                ));
            }
        }
    }

    None
}

fn advance_recurring_next_run(schedule: &mut TaskSchedule, now: DateTime<Utc>) {
    match schedule.kind {
        ScheduleKind::Interval | ScheduleKind::Cron => {
            if schedule.enabled && !schedule.max_runs.is_some_and(|m| schedule.run_count >= m) {
                if let Ok(next_at) = compute_next_run_at(schedule, now) {
                    schedule.next_run_at = next_at;
                }
            } else {
                schedule.next_run_at = None;
            }
        }
        ScheduleKind::Once => {
            // Non-recurring `once` schedules keep their original `run_at` when skipped busy.
        }
    }
}

async fn launch_scheduled_workflow_run(
    state: &AppState,
    task: &TaskNode,
    schedule: &TaskSchedule,
    actor: &str,
) -> LokiroResult<(lokiro_core::WorkflowRun, RunMode, RunDispatchMode)> {
    let ws = state.store.get_workspace(&task.workspace_id).await?;
    let tasks = state.store.list_tasks(&task.workspace_id, None).await?;
    let edges = state.store.list_edges(&task.workspace_id).await?;
    let docs = state.store.list_context_docs(&task.workspace_id).await?;

    let options = CompileOptions {
        entry_task_ids: vec![task.id.clone()],
        include_pinned_context: true,
    };
    let plan = compile_workflow_with_docs(&tasks, &edges, &docs, &options.entry_task_ids, &options)?;
    if plan.has_errors {
        let errs = plan
            .diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .map(|d| d.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(LokiroError::Validation(format!(
            "cannot trigger scheduled task '{}': compiled plan has errors ({errs})",
            task.id
        )));
    }

    let run_mode = schedule.run_mode.unwrap_or(ws.default_run_mode);
    let started = state
        .store
        .start_run_with_options(
            &task.workspace_id,
            plan,
            actor,
            StartRunOptions {
                resume_from_checkpoint: false,
                supersede_active_runs: false,
                run_mode,
            },
        )
        .await?;
    let run = started.run;

    let is_turbo = run.run_mode == RunMode::Turbo;
    state.set_run_turbo_mode(&run.id, is_turbo).await;
    state.reconcile_workspace_leases(&task.workspace_id).await;

    let dispatch_mode = match schedule.dispatch_mode {
        ScheduleDispatchMode::Mock => RunDispatchMode::Mock,
        ScheduleDispatchMode::Live => RunDispatchMode::Live,
    };
    state
        .store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(),
            workspace_id: task.workspace_id.clone(),
            dispatch_mode,
            decomposing: false,
            override_provider: None,
            override_model: None,
            override_effort: None,
            recovery_attempts: 0,
            last_error: None,
            updated_at: Utc::now(),
        })
        .await?;

    Ok((run, run_mode, dispatch_mode))
}

async fn emit_dispatch_commands(state: &AppState, run_id: &str, run_mode: RunMode, dispatch_mode: RunDispatchMode) {
    if run_mode == RunMode::Turbo {
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::SetRunTurboMode {
                run_id: run_id.to_string(),
                enabled: true,
            })
            .await;
    }
    match dispatch_mode {
        RunDispatchMode::Mock => {
            let _ = state
                .orchestrator_tx
                .send(OrchestratorCommand::DispatchMock {
                    run_id: run_id.to_string(),
                })
                .await;
        }
        RunDispatchMode::Live => {
            let _ = state
                .orchestrator_tx
                .send(OrchestratorCommand::DispatchLive {
                    run_id: run_id.to_string(),
                })
                .await;
        }
        RunDispatchMode::None => {}
    }
}

enum ExecuteSingleOutcome {
    Triggered(TriggerScheduleOutcome),
    SkippedBusy { reason: String },
    Failed { error: String },
}

async fn execute_scheduled_task_inner(
    state: &AppState,
    task_id: &str,
    actor: &str,
    now: DateTime<Utc>,
    trigger_source: &'static str,
    advance_on_busy: bool,
    require_enabled: bool,
) -> LokiroResult<ExecuteSingleOutcome> {
    if !state.try_begin_scheduled_task(task_id).await {
        return Ok(ExecuteSingleOutcome::SkippedBusy {
            reason: "scheduled trigger already in flight for task".to_string(),
        });
    }
    let _task_guard = ScheduledTaskGuard {
        state: state.clone(),
        task_id: task_id.to_string(),
    };

    let task = state.store.get_task(task_id).await?;
    let mut schedule = read_task_schedule(&task)
        .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}' has no configured schedule")))?;

    if require_enabled {
        if !schedule.enabled {
            return Ok(ExecuteSingleOutcome::SkippedBusy {
                reason: "schedule was disabled before execution".to_string(),
            });
        }
        if schedule.next_run_at.is_none_or(|next_at| next_at > now) {
            return Ok(ExecuteSingleOutcome::SkippedBusy {
                reason: "schedule is no longer due".to_string(),
            });
        }
    }

    let eff_priority = effective_task_priority(&task);
    let prio_level = task_priority_level(&task);

    // Overlap / busy guard
    if let Some((reason, active_run_id)) = find_busy_reason(state, &task).await {
        schedule.last_status = ScheduleLastStatus::SkippedBusy;
        if advance_on_busy {
            advance_recurring_next_run(&mut schedule, now);
        }
        let _ = save_task_schedule(&state.store, task_id, Some(&schedule)).await;
        let _ = state
            .store
            .append_audit_event(
                &task.workspace_id,
                active_run_id.as_deref(),
                Some(&task.id),
                None,
                "task.schedule_skipped",
                actor,
                json!({
                    "reason": &reason,
                    "trigger_source": trigger_source,
                    "task_status": task.status,
                    "active_run_id": active_run_id,
                    "priority": eff_priority,
                    "priority_level": prio_level,
                    "last_status": schedule.last_status,
                    "next_run_at": schedule.next_run_at,
                }),
            )
            .await;
        return Ok(ExecuteSingleOutcome::SkippedBusy { reason });
    }

    match launch_scheduled_workflow_run(state, &task, &schedule, actor).await {
        Ok((run, run_mode, dispatch_mode)) => {
            schedule.run_count = schedule.run_count.saturating_add(1);
            schedule.last_run_at = Some(now);
            schedule.last_run_id = Some(run.id.clone());
            schedule.last_error = None;

            let reached_limit = schedule.kind == ScheduleKind::Once
                || schedule.max_runs.is_some_and(|m| schedule.run_count >= m);

            if reached_limit {
                schedule.enabled = false;
                schedule.next_run_at = None;
                schedule.last_status = ScheduleLastStatus::Completed;
            } else {
                schedule.last_status = ScheduleLastStatus::Triggered;
                if schedule.enabled {
                    schedule.next_run_at = compute_next_run_at(&schedule, now).ok().flatten();
                } else {
                    schedule.next_run_at = None;
                }
            }

            // Persist schedule metadata BEFORE dispatching workers so workers never race on task.version.
            save_task_schedule(&state.store, task_id, Some(&schedule)).await?;

            let _ = state
                .store
                .append_audit_event(
                    &task.workspace_id,
                    Some(&run.id),
                    Some(&task.id),
                    None,
                    "task.schedule_triggered",
                    actor,
                    json!({
                        "run_id": &run.id,
                        "trigger_source": trigger_source,
                        "priority": eff_priority,
                        "priority_level": prio_level,
                        "kind": schedule.kind,
                        "run_mode": run_mode,
                        "dispatch_mode": schedule.dispatch_mode,
                        "run_count": schedule.run_count,
                        "last_status": schedule.last_status,
                        "next_run_at": schedule.next_run_at,
                        "enabled": schedule.enabled,
                    }),
                )
                .await;

            emit_dispatch_commands(state, &run.id, run_mode, dispatch_mode).await;

            Ok(ExecuteSingleOutcome::Triggered(TriggerScheduleOutcome {
                task_id: task.id,
                workspace_id: task.workspace_id,
                run_id: run.id,
                schedule,
            }))
        }
        Err(err) => {
            let err_msg = err.to_string();
            schedule.last_run_at = Some(now);
            schedule.last_status = ScheduleLastStatus::Failed;
            schedule.last_error = Some(err_msg.clone());
            if schedule.kind == ScheduleKind::Once {
                schedule.enabled = false;
                schedule.next_run_at = None;
            } else if advance_on_busy {
                advance_recurring_next_run(&mut schedule, now);
            }
            let _ = save_task_schedule(&state.store, task_id, Some(&schedule)).await;
            let _ = state
                .store
                .append_audit_event(
                    &task.workspace_id,
                    None,
                    Some(&task.id),
                    None,
                    "task.schedule_failed",
                    actor,
                    json!({
                        "error": &err_msg,
                        "trigger_source": trigger_source,
                        "priority": eff_priority,
                        "priority_level": prio_level,
                        "last_status": schedule.last_status,
                        "next_run_at": schedule.next_run_at,
                        "enabled": schedule.enabled,
                    }),
                )
                .await;
            Ok(ExecuteSingleOutcome::Failed { error: err_msg })
        }
    }
}

/// Evaluates all enabled due schedules (`next_run_at <= now`) across all workspaces in strict
/// priority order (`P0 > P1 > P2 > P3`, then `next_run_at ASC`, `created_at ASC`, `task_id ASC`).
///
/// Serialized via `state.scheduler_tick_lock` so concurrent ticks never double-trigger a task.
pub async fn run_due_schedules_tick(state: &AppState, now: DateTime<Utc>) -> ScheduleTickReport {
    let _tick_guard = state.scheduler_tick_lock.lock().await;
    let mut report = ScheduleTickReport::default();

    let due_tasks = match list_due_scheduled_tasks_all_workspaces(&state.store, now).await {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!(error = %err, "failed to enumerate due scheduled tasks");
            return report;
        }
    };

    report.due_count = due_tasks.len();

    for (task, _sched) in due_tasks {
        let tid = task.id.clone();
        match execute_scheduled_task_inner(
            state,
            &tid,
            "system:scheduler",
            now,
            "scheduled_tick",
            true,
            true,
        )
        .await
        {
            Ok(ExecuteSingleOutcome::Triggered(outcome)) => {
                report.triggered += 1;
                report.triggered_task_ids.push(outcome.task_id);
                report.triggered_run_ids.push(outcome.run_id);
            }
            Ok(ExecuteSingleOutcome::SkippedBusy { .. }) => {
                report.skipped_busy += 1;
                report.skipped_task_ids.push(tid);
            }
            Ok(ExecuteSingleOutcome::Failed { .. }) => {
                report.failed += 1;
                report.failed_task_ids.push(tid);
            }
            Err(err) => {
                tracing::warn!(task_id = %tid, error = %err, "unexpected error while running due schedule");
                report.failed += 1;
                report.failed_task_ids.push(tid);
            }
        }
    }

    report
}

/// Immediately triggers a task's configured schedule (manual trigger endpoint).
///
/// Returns `LokiroError::NotFound` if the task has no schedule, `LokiroError::Conflict` if the
/// task is currently busy/active, or `LokiroError::Validation` if compilation/start fails.
pub async fn trigger_scheduled_task_now(
    state: &AppState,
    task_id: &str,
    actor: &str,
    now: DateTime<Utc>,
) -> LokiroResult<TriggerScheduleOutcome> {
    let clean_actor = if actor.trim().is_empty() { "human_director" } else { actor.trim() };
    match execute_scheduled_task_inner(
        state,
        task_id,
        clean_actor,
        now,
        "manual",
        false,
        false,
    )
    .await?
    {
        ExecuteSingleOutcome::Triggered(outcome) => Ok(outcome),
        ExecuteSingleOutcome::SkippedBusy { reason } => {
            Err(LokiroError::Conflict(format!("scheduled task '{task_id}' skipped (busy): {reason}")))
        }
        ExecuteSingleOutcome::Failed { error } => Err(LokiroError::Validation(error)),
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn priority_tier_mapping_and_buckets_match_contract() {
        assert_eq!(PriorityLevel::P0.weight(), 100);
        assert_eq!(PriorityLevel::P1.weight(), 70);
        assert_eq!(PriorityLevel::P2.weight(), 40);
        assert_eq!(PriorityLevel::P3.weight(), 10);

        assert_eq!(PriorityLevel::from_priority(150), PriorityLevel::P0);
        assert_eq!(PriorityLevel::from_priority(90), PriorityLevel::P0);
        assert_eq!(PriorityLevel::from_priority(89), PriorityLevel::P1);
        assert_eq!(PriorityLevel::from_priority(60), PriorityLevel::P1);
        assert_eq!(PriorityLevel::from_priority(59), PriorityLevel::P2);
        assert_eq!(PriorityLevel::from_priority(30), PriorityLevel::P2);
        assert_eq!(PriorityLevel::from_priority(29), PriorityLevel::P3);
        assert_eq!(PriorityLevel::from_priority(10), PriorityLevel::P3);
        assert_eq!(PriorityLevel::from_priority(0), PriorityLevel::P3);
        assert_eq!(PriorityLevel::from_priority(-5), PriorityLevel::P3);

        assert_eq!(PriorityLevel::parse("p0").unwrap(), PriorityLevel::P0);
        assert_eq!(PriorityLevel::parse(" P2 ").unwrap(), PriorityLevel::P2);
        assert!(PriorityLevel::parse("P9").is_err());
    }

    #[test]
    fn cron_parser_supports_wildcards_steps_ranges_lists_and_sunday_aliases() {
        let base = Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap();

        // */15 * * * *
        let c1 = parse_cron_expr("*/15 * * * *").unwrap();
        assert_eq!(next_cron_after(&c1, base).unwrap(), Utc.with_ymd_and_hms(2026, 1, 1, 12, 15, 0).unwrap());

        // Range with step + list: 5,20-40/10 13-15/2 * * *
        let c2 = parse_cron_expr("5,20-40/10 13-15/2 * * *").unwrap();
        let t1 = next_cron_after(&c2, base).unwrap();
        assert_eq!(t1, Utc.with_ymd_and_hms(2026, 1, 1, 13, 5, 0).unwrap());
        let t2 = next_cron_after(&c2, t1).unwrap();
        assert_eq!(t2, Utc.with_ymd_and_hms(2026, 1, 1, 13, 20, 0).unwrap());
        let t3 = next_cron_after(&c2, t2).unwrap();
        assert_eq!(t3, Utc.with_ymd_and_hms(2026, 1, 1, 13, 30, 0).unwrap());
        let t4 = next_cron_after(&c2, t3).unwrap();
        assert_eq!(t4, Utc.with_ymd_and_hms(2026, 1, 1, 13, 40, 0).unwrap());
        let t5 = next_cron_after(&c2, t4).unwrap();
        assert_eq!(t5, Utc.with_ymd_and_hms(2026, 1, 1, 15, 5, 0).unwrap());

        // DOW 7 == Sunday (2026-01-04 is Sunday)
        let c_sun = parse_cron_expr("0 9 * * 7").unwrap();
        assert_eq!(next_cron_after(&c_sun, base).unwrap(), Utc.with_ymd_and_hms(2026, 1, 4, 9, 0, 0).unwrap());

        // DOW 5-7 includes Fri(2026-01-02), Sat(2026-01-03), Sun(2026-01-04)
        let c_wknd = parse_cron_expr("0 0 * * 5-7").unwrap();
        let f = next_cron_after(&c_wknd, base).unwrap();
        assert_eq!(f, Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap());
        let sat = next_cron_after(&c_wknd, f).unwrap();
        assert_eq!(sat, Utc.with_ymd_and_hms(2026, 1, 3, 0, 0, 0).unwrap());
        let sun = next_cron_after(&c_wknd, sat).unwrap();
        assert_eq!(sun, Utc.with_ymd_and_hms(2026, 1, 4, 0, 0, 0).unwrap());

        // Leap year Feb 29
        let c_leap = parse_cron_expr("0 0 29 2 *").unwrap();
        assert_eq!(next_cron_after(&c_leap, base).unwrap(), Utc.with_ymd_and_hms(2028, 2, 29, 0, 0, 0).unwrap());

        // Invalid expressions rejected
        assert!(parse_cron_expr("* * * *").is_err());
        assert!(parse_cron_expr("* * * * * *").is_err());
        assert!(parse_cron_expr("*/0 * * * *").is_err());
        assert!(parse_cron_expr("60 * * * *").is_err());
        assert!(parse_cron_expr("0 24 * * *").is_err());
        assert!(parse_cron_expr("0 0 0 * *").is_err());
        assert!(parse_cron_expr("0 0 * 13 *").is_err());
        assert!(parse_cron_expr("0 0 * * 8").is_err());
        assert!(parse_cron_expr("10-5 * * * *").is_err());
        assert!(parse_cron_expr("1,,2 * * * *").is_err());

        // Impossible calendar date Feb 31 rejected by next_cron_after / validate_schedule_spec
        assert!(validate_schedule_spec(ScheduleKind::Cron, Some("0 0 31 2 *"), None, None, Some("UTC"), None, base, 5).is_err());
    }

    #[test]
    fn interval_validation_enforces_minimum_30_seconds() {
        let base = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        assert!(validate_schedule_spec(ScheduleKind::Interval, None, Some(29), None, Some("UTC"), None, base, 5).is_err());
        let (tz, runs) = validate_schedule_spec(ScheduleKind::Interval, None, Some(30), None, None, None, base, 5).unwrap();
        assert_eq!(tz, "UTC");
        assert_eq!(runs.len(), 5);
        assert_eq!(runs[0], Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 30).unwrap());
        assert_eq!(runs[4], Utc.with_ymd_and_hms(2026, 1, 1, 0, 2, 30).unwrap());
    }
}
