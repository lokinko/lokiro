//! Reusable scheduled-execution domain models and pure-Rust 5-field UTC cron engine.
//!
//! Designed to serve both `TaskNode` schedules and upcoming To-Do List items without introducing
//! any external cron crate dependencies.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Datelike, Duration as ChronoDuration, TimeZone, Timelike, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::{LokiroError, LokiroResult, RunMode};

/// Minimum allowed repeat interval for [`ScheduleKind::Interval`] schedules (30 seconds).
pub const MIN_SCHEDULE_INTERVAL_SECONDS: u64 = 30;

/// Maximum allowed repeat interval (10 years in seconds) to guard against timestamp overflow.
pub const MAX_SCHEDULE_INTERVAL_SECONDS: u64 = 10 * 365 * 86_400;

/// Canonical metadata key storing the schedule snapshot on `TaskNode.metadata`.
pub const SCHEDULE_METADATA_KEY: &str = "schedule";

/// Canonical supported timezone string for schedule evaluation.
pub const DEFAULT_SCHEDULE_TIMEZONE: &str = "UTC";

/// Maximum year span searched by [`CronExpr::next_fire_after`] (covers leap-year & weekday cycles).
const CRON_MAX_SEARCH_YEARS: i32 = 28;

fn default_true() -> bool { true }
fn default_schedule_timezone() -> String { DEFAULT_SCHEDULE_TIMEZONE.to_string() }
fn default_json_object() -> Value { Value::Object(Map::new()) }

/// Recurrence kind for a task or To-Do schedule.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleKind {
    Once,
    Interval,
    Cron,
}

impl ScheduleKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Interval => "interval",
            Self::Cron => "cron",
        }
    }
}

impl fmt::Display for ScheduleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScheduleKind {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "once" => Ok(Self::Once),
            "interval" => Ok(Self::Interval),
            "cron" => Ok(Self::Cron),
            other => Err(LokiroError::Validation(format!(
                "invalid ScheduleKind value: '{other}' (expected once, interval, or cron)"
            ))),
        }
    }
}

/// Dispatch mode used when a schedule triggers a workflow run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleDispatchMode {
    #[default]
    Live,
    Mock,
}

impl ScheduleDispatchMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Mock => "mock",
        }
    }
}

impl fmt::Display for ScheduleDispatchMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScheduleDispatchMode {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "live" => Ok(Self::Live),
            "mock" => Ok(Self::Mock),
            other => Err(LokiroError::Validation(format!(
                "invalid ScheduleDispatchMode value: '{other}' (expected live or mock)"
            ))),
        }
    }
}

/// Latest execution status recorded for a schedule trigger.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunStatus {
    #[default]
    Idle,
    Triggered,
    SkippedBusy,
    Completed,
    Failed,
}

impl ScheduleRunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Triggered => "triggered",
            Self::SkippedBusy => "skipped_busy",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for ScheduleRunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScheduleRunStatus {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "idle" => Ok(Self::Idle),
            "triggered" => Ok(Self::Triggered),
            "skipped_busy" => Ok(Self::SkippedBusy),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            other => Err(LokiroError::Validation(format!(
                "invalid ScheduleRunStatus value: '{other}'"
            ))),
        }
    }
}

/// Declarative schedule configuration submitted via REST / metadata and validated before persistence.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TaskScheduleSpec {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub kind: ScheduleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_at: Option<DateTime<Utc>>,
    #[serde(default = "default_schedule_timezone")]
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_override: Option<i32>,
    #[serde(default)]
    pub run_mode: RunMode,
    #[serde(default)]
    pub dispatch_mode: ScheduleDispatchMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
    #[serde(default = "default_json_object")]
    pub metadata: Value,
}

impl TaskScheduleSpec {
    /// Extracts a [`TaskScheduleSpec`] from `task.metadata["schedule"]`, if present and valid.
    ///
    /// Compatible with both bare [`TaskScheduleSpec`] payloads and full [`TaskScheduleRecord`]
    /// snapshots written into `task.metadata["schedule"]`.
    pub fn from_task_metadata(metadata: &Value) -> Option<Self> {
        let raw = metadata.as_object()?.get(SCHEDULE_METADATA_KEY)?;
        if raw.is_null() {
            return None;
        }
        serde_json::from_value(raw.clone()).ok()
    }

    /// Writes this schedule specification into `metadata["schedule"]`.
    ///
    /// Initializes `metadata` as a JSON object if it is not already one.
    pub fn write_to_task_metadata(&self, metadata: &mut Value) {
        if !metadata.is_object() {
            *metadata = Value::Object(Map::new());
        }
        if let Some(obj) = metadata.as_object_mut()
            && let Ok(val) = serde_json::to_value(self)
        {
            obj.insert(SCHEDULE_METADATA_KEY.to_string(), val);
        }
    }

    /// Removes `"schedule"` from `metadata` if present.
    pub fn remove_from_task_metadata(metadata: &mut Value) -> bool {
        metadata
            .as_object_mut()
            .and_then(|obj| obj.remove(SCHEDULE_METADATA_KEY))
            .is_some()
    }
}

/// Persisted schedule record combining declarative configuration and live runtime state.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TaskScheduleRecord {
    pub id: String,
    pub workspace_id: String,
    pub task_id: String,
    pub enabled: bool,
    pub kind: ScheduleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_at: Option<DateTime<Utc>>,
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_override: Option<i32>,
    #[serde(default)]
    pub run_mode: RunMode,
    #[serde(default)]
    pub dispatch_mode: ScheduleDispatchMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_id: Option<String>,
    #[serde(default)]
    pub last_status: ScheduleRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub run_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
    #[serde(default = "default_json_object")]
    pub metadata: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl TaskScheduleRecord {
    /// Projects this persisted record back into its [`TaskScheduleSpec`] configuration.
    pub fn to_spec(&self) -> TaskScheduleSpec {
        TaskScheduleSpec {
            enabled: self.enabled,
            kind: self.kind,
            cron_expr: self.cron_expr.clone(),
            interval_seconds: self.interval_seconds,
            run_at: self.run_at,
            timezone: self.timezone.clone(),
            priority_override: self.priority_override,
            run_mode: self.run_mode,
            dispatch_mode: self.dispatch_mode,
            max_runs: self.max_runs,
            metadata: self.metadata.clone(),
        }
    }

    /// Reads a full [`TaskScheduleRecord`] snapshot from `task.metadata["schedule"]`, if present.
    pub fn from_task_metadata(metadata: &Value) -> Option<Self> {
        let raw = metadata.as_object()?.get(SCHEDULE_METADATA_KEY)?;
        if raw.is_null() {
            return None;
        }
        serde_json::from_value(raw.clone()).ok()
    }

    /// Synchronizes this full schedule snapshot (config + runtime fields) into `metadata["schedule"]`.
    pub fn write_to_task_metadata(&self, metadata: &mut Value) {
        if !metadata.is_object() {
            *metadata = Value::Object(Map::new());
        }
        if let Some(obj) = metadata.as_object_mut()
            && let Ok(val) = serde_json::to_value(self)
        {
            obj.insert(SCHEDULE_METADATA_KEY.to_string(), val);
        }
    }
}

/// Pure-Rust 5-field UTC cron expression (`minute hour dom month dow`).
///
/// Supported field syntax:
/// - `*` (wildcard)
/// - `*/n` (step from field minimum)
/// - `a` (single integer)
/// - `a-b` (inclusive range)
/// - `a-b/n` (stepped inclusive range)
/// - `a/n` (stepped from `a` through field maximum)
/// - comma-separated lists `a,b,c` combining any of the above
/// - day-of-week `0` and `7` both represent Sunday (`0=Sun, 1=Mon, ..., 6=Sat, 7=Sun`)
///
/// When both `dom` and `dow` are restricted (neither is `*`), standard Vixie/POSIX cron OR
/// semantics apply: a day matches if either `dom` or `dow` matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    source: String,
    minutes: u64,
    hours: u32,
    dom: u32,
    months: u16,
    dow: u8,
    dom_is_wildcard: bool,
    dow_is_wildcard: bool,
}

fn parse_u8_strict(raw: &str, field_name: &str) -> LokiroResult<u8> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(LokiroError::Validation(format!(
            "invalid integer '{raw}' in cron {field_name} field"
        )));
    }
    raw.parse::<u8>().map_err(|_| {
        LokiroError::Validation(format!(
            "value '{raw}' out of range in cron {field_name} field"
        ))
    })
}

fn parse_cron_field(
    raw: &str,
    min: u8,
    max: u8,
    field_name: &str,
    map_seven_to_zero: bool,
) -> LokiroResult<(u64, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(LokiroError::Validation(format!(
            "empty cron {field_name} field"
        )));
    }

    let is_wildcard = trimmed == "*";
    let mut mask: u64 = 0;

    for item in trimmed.split(',') {
        if item.is_empty() {
            return Err(LokiroError::Validation(format!(
                "empty list item in cron {field_name} field '{trimmed}'"
            )));
        }

        let (base, step) = match item.split_once('/') {
            Some((lhs, rhs)) => {
                if rhs.contains('/') {
                    return Err(LokiroError::Validation(format!(
                        "multiple '/' separators in cron {field_name} item '{item}'"
                    )));
                }
                let step_val = parse_u8_strict(rhs, field_name)?;
                if step_val == 0 {
                    return Err(LokiroError::Validation(format!(
                        "cron {field_name} step must be >= 1 in '{item}'"
                    )));
                }
                (lhs, step_val)
            }
            None => (item, 1),
        };

        let (start, end) = if base == "*" {
            // For dow (`0..=6`, with `7` as alias for `0`), `*` and `*/n` sweep `0..=6`.
            let wildcard_max = if map_seven_to_zero { 6 } else { max };
            (min, wildcard_max)
        } else if let Some((lo_s, hi_s)) = base.split_once('-') {
            if hi_s.contains('-') {
                return Err(LokiroError::Validation(format!(
                    "multiple '-' separators in cron {field_name} item '{item}'"
                )));
            }
            let lo = parse_u8_strict(lo_s, field_name)?;
            let hi = parse_u8_strict(hi_s, field_name)?;
            if lo < min || lo > max || hi < min || hi > max {
                return Err(LokiroError::Validation(format!(
                    "cron {field_name} range '{lo}-{hi}' out of bounds ({min}..={max})"
                )));
            }
            if lo > hi {
                return Err(LokiroError::Validation(format!(
                    "cron {field_name} range '{lo}-{hi}' has start > end"
                )));
            }
            (lo, hi)
        } else {
            let val = parse_u8_strict(base, field_name)?;
            if val < min || val > max {
                return Err(LokiroError::Validation(format!(
                    "cron {field_name} value {val} out of bounds ({min}..={max})"
                )));
            }
            if item.contains('/') {
                let step_end = if map_seven_to_zero && val <= 6 { 6 } else { max };
                (val, step_end)
            } else {
                (val, val)
            }
        };

        let mut v = start;
        loop {
            let bit = if map_seven_to_zero && v == 7 { 0 } else { v };
            mask |= 1u64 << bit;
            match v.checked_add(step) {
                Some(next) if next <= end => v = next,
                _ => break,
            }
        }
    }

    if mask == 0 {
        return Err(LokiroError::Validation(format!(
            "cron {field_name} field '{trimmed}' matched no values"
        )));
    }

    Ok((mask, is_wildcard))
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap_year(year) { 29 } else { 28 },
        _ => 0,
    }
}

fn next_set_bit_u64(mask: u64, from: u32, max: u32) -> Option<u32> {
    if from > max {
        return None;
    }
    let shifted = mask >> from;
    if shifted == 0 {
        return None;
    }
    let candidate = from + shifted.trailing_zeros();
    (candidate <= max).then_some(candidate)
}

impl CronExpr {
    /// Parses a standard 5-field UTC cron expression (`min hour dom month dow`).
    pub fn parse(expr: &str) -> LokiroResult<Self> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(LokiroError::Validation(format!(
                "cron expression must have exactly 5 whitespace-separated fields (got {} in '{}')",
                fields.len(),
                expr.trim()
            )));
        }

        let (minutes, _) = parse_cron_field(fields[0], 0, 59, "minute", false)?;
        let (hours, _) = parse_cron_field(fields[1], 0, 23, "hour", false)?;
        let (dom, dom_is_wildcard) = parse_cron_field(fields[2], 1, 31, "day-of-month", false)?;
        let (months, _) = parse_cron_field(fields[3], 1, 12, "month", false)?;
        let (dow, dow_is_wildcard) = parse_cron_field(fields[4], 0, 7, "day-of-week", true)?;

        Ok(Self {
            source: fields.join(" "),
            minutes,
            hours: hours as u32,
            dom: dom as u32,
            months: months as u16,
            dow: dow as u8,
            dom_is_wildcard,
            dow_is_wildcard,
        })
    }

    /// Returns the canonical whitespace-normalized cron expression string.
    pub fn as_str(&self) -> &str {
        &self.source
    }

    fn matches_month(&self, month: u32) -> bool {
        (1..=12).contains(&month) && (self.months & (1u16 << month)) != 0
    }

    fn matches_hour(&self, hour: u32) -> bool {
        hour <= 23 && (self.hours & (1u32 << hour)) != 0
    }

    fn matches_minute(&self, minute: u32) -> bool {
        minute <= 59 && (self.minutes & (1u64 << minute)) != 0
    }

    fn matches_day(&self, year: i32, month: u32, day: u32) -> bool {
        let Some(date) = chrono::NaiveDate::from_ymd_opt(year, month, day) else {
            return false;
        };
        let dom_match = (self.dom & (1u32 << day)) != 0;
        let dow_num = date.weekday().num_days_from_sunday();
        let dow_match = (self.dow & (1u8 << dow_num)) != 0;

        match (self.dom_is_wildcard, self.dow_is_wildcard) {
            (true, true) => true,
            (true, false) => dow_match,
            (false, true) => dom_match,
            (false, false) => dom_match || dow_match,
        }
    }

    /// Returns `true` if `dt` (truncated to minute precision) matches all 5 cron fields in UTC.
    pub fn matches(&self, dt: DateTime<Utc>) -> bool {
        self.matches_month(dt.month())
            && self.matches_day(dt.year(), dt.month(), dt.day())
            && self.matches_hour(dt.hour())
            && self.matches_minute(dt.minute())
    }

    /// Computes the earliest UTC timestamp strictly after `after` matching this cron expression.
    ///
    /// Returns `None` if no valid calendar date matches within [`CRON_MAX_SEARCH_YEARS`] years
    /// (for example, an impossible date such as `0 0 31 2 *`).
    pub fn next_fire_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let base_minute = after
            .with_second(0)?
            .with_nanosecond(0)?;
        let start = base_minute.checked_add_signed(ChronoDuration::minutes(1))?;

        let mut year = start.year();
        let mut month = start.month();
        let mut day = start.day();
        let mut hour = start.hour();
        let mut minute = start.minute();

        let max_year = year.saturating_add(CRON_MAX_SEARCH_YEARS);
        let first_month = next_set_bit_u64(u64::from(self.months), 1, 12)?;
        let first_hour = next_set_bit_u64(u64::from(self.hours), 0, 23)?;
        let first_minute = next_set_bit_u64(self.minutes, 0, 59)?;

        while year <= max_year {
            // 1. Align month
            if !self.matches_month(month) {
                if let Some(next_m) = next_set_bit_u64(u64::from(self.months), month + 1, 12) {
                    month = next_m;
                } else {
                    year = year.checked_add(1)?;
                    month = first_month;
                }
                day = 1;
                hour = first_hour;
                minute = first_minute;
                continue;
            }

            // 2. Align day within month
            let dim = days_in_month(year, month);
            if day > dim {
                if month == 12 {
                    year = year.checked_add(1)?;
                    month = first_month;
                } else {
                    month += 1;
                }
                day = 1;
                hour = first_hour;
                minute = first_minute;
                continue;
            }
            if !self.matches_day(year, month, day) {
                day += 1;
                hour = first_hour;
                minute = first_minute;
                continue;
            }

            // 3. Align hour
            if !self.matches_hour(hour) {
                if let Some(next_h) = next_set_bit_u64(u64::from(self.hours), hour + 1, 23) {
                    hour = next_h;
                    minute = first_minute;
                } else {
                    day += 1;
                    hour = first_hour;
                    minute = first_minute;
                }
                continue;
            }

            // 4. Align minute
            if !self.matches_minute(minute) {
                if let Some(next_min) = next_set_bit_u64(self.minutes, minute + 1, 59) {
                    minute = next_min;
                } else {
                    hour += 1;
                    minute = first_minute;
                    continue;
                }
            }

            return Utc
                .with_ymd_and_hms(year, month, day, hour, minute, 0)
                .single();
        }

        None
    }

    /// Computes up to `count` upcoming UTC fire timestamps strictly after `after`.
    pub fn preview_next_runs(&self, after: DateTime<Utc>, count: usize) -> Vec<DateTime<Utc>> {
        let mut out = Vec::with_capacity(count.min(128));
        let mut cursor = after;
        for _ in 0..count {
            let Some(next) = self.next_fire_after(cursor) else {
                break;
            };
            out.push(next);
            cursor = next;
        }
        out
    }
}

impl fmt::Display for CronExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

impl FromStr for CronExpr {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Validates timezone string and returns canonical `"UTC"`.
pub fn validate_schedule_timezone(timezone: &str) -> LokiroResult<&'static str> {
    let trimmed = timezone.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("UTC") {
        Ok(DEFAULT_SCHEDULE_TIMEZONE)
    } else {
        Err(LokiroError::Validation(format!(
            "unsupported schedule timezone '{trimmed}'; only 'UTC' is supported"
        )))
    }
}

/// Validates a [`TaskScheduleSpec`] and computes its next scheduled UTC fire time relative to `now`.
///
/// Validation runs even when `spec.enabled == false` so malformed cron expressions, sub-minimum
/// intervals, missing `run_at`, invalid timezones, or `max_runs == Some(0)` are rejected eagerly.
/// When `spec.enabled == false`, returns `Ok(None)`.
pub fn validate_and_compute_next_run(
    spec: &TaskScheduleSpec,
    now: DateTime<Utc>,
) -> LokiroResult<Option<DateTime<Utc>>> {
    let _ = validate_schedule_timezone(&spec.timezone)?;

    if spec.max_runs == Some(0) {
        return Err(LokiroError::Validation(
            "schedule max_runs must be >= 1 when specified".to_string(),
        ));
    }

    match spec.kind {
        ScheduleKind::Once => {
            let run_at = spec.run_at.ok_or_else(|| {
                LokiroError::Validation("once schedule requires run_at (RFC3339 UTC)".to_string())
            })?;
            if !spec.enabled {
                return Ok(None);
            }
            if run_at < now {
                return Err(LokiroError::Validation(format!(
                    "once schedule run_at ({}) must not be in the past (now: {})",
                    run_at.to_rfc3339(),
                    now.to_rfc3339()
                )));
            }
            Ok(Some(run_at))
        }
        ScheduleKind::Interval => {
            let secs = spec.interval_seconds.ok_or_else(|| {
                LokiroError::Validation(format!(
                    "interval schedule requires interval_seconds >= {MIN_SCHEDULE_INTERVAL_SECONDS}"
                ))
            })?;
            if secs < MIN_SCHEDULE_INTERVAL_SECONDS {
                return Err(LokiroError::Validation(format!(
                    "interval_seconds must be >= {MIN_SCHEDULE_INTERVAL_SECONDS} (got {secs})"
                )));
            }
            if secs > MAX_SCHEDULE_INTERVAL_SECONDS {
                return Err(LokiroError::Validation(format!(
                    "interval_seconds must be <= {MAX_SCHEDULE_INTERVAL_SECONDS} (got {secs})"
                )));
            }
            if !spec.enabled {
                return Ok(None);
            }
            let next = now
                .checked_add_signed(ChronoDuration::seconds(secs as i64))
                .ok_or_else(|| LokiroError::Validation("interval schedule timestamp overflow".into()))?;
            Ok(Some(next))
        }
        ScheduleKind::Cron => {
            let raw_expr = spec
                .cron_expr
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    LokiroError::Validation("cron schedule requires a 5-field cron_expr".to_string())
                })?;
            let cron = CronExpr::parse(raw_expr)?;
            let next = cron.next_fire_after(now).ok_or_else(|| {
                LokiroError::Validation(format!(
                    "cron expression '{}' has no valid upcoming UTC fire time",
                    cron.as_str()
                ))
            })?;
            if !spec.enabled {
                return Ok(None);
            }
            Ok(Some(next))
        }
    }
}

/// Computes the next UTC fire time after a schedule trigger has occurred at `now` with `new_run_count`.
///
/// One-shot (`Once`) schedules and schedules that have reached `max_runs` return `Ok(None)`.
pub fn compute_next_run_after_trigger(
    spec: &TaskScheduleSpec,
    now: DateTime<Utc>,
    new_run_count: u64,
) -> LokiroResult<Option<DateTime<Utc>>> {
    if !spec.enabled {
        return Ok(None);
    }
    if spec.max_runs.is_some_and(|max| new_run_count >= max) {
        return Ok(None);
    }
    match spec.kind {
        ScheduleKind::Once => Ok(None),
        ScheduleKind::Interval | ScheduleKind::Cron => validate_and_compute_next_run(spec, now),
    }
}

/// Validates `spec` and previews up to `count` upcoming UTC fire times starting after `now`.
pub fn preview_schedule_runs(
    spec: &TaskScheduleSpec,
    now: DateTime<Utc>,
    count: usize,
) -> LokiroResult<Vec<DateTime<Utc>>> {
    // Validate strictly with the caller's enabled flag first.
    let first = validate_and_compute_next_run(spec, now)?;
    if count == 0 {
        return Ok(Vec::new());
    }
    let limit = spec.max_runs.map_or(count, |m| count.min(m as usize));
    if limit == 0 {
        return Ok(Vec::new());
    }

    match spec.kind {
        ScheduleKind::Once => {
            if let Some(dt) = first {
                Ok(vec![dt])
            } else if let Some(run_at) = spec.run_at
                && run_at >= now
            {
                Ok(vec![run_at])
            } else {
                Ok(Vec::new())
            }
        }
        ScheduleKind::Interval => {
            let secs = spec.interval_seconds.unwrap_or(MIN_SCHEDULE_INTERVAL_SECONDS) as i64;
            let mut out = Vec::with_capacity(limit.min(128));
            let mut cursor = now;
            for _ in 0..limit {
                let Some(next) = cursor.checked_add_signed(ChronoDuration::seconds(secs)) else {
                    break;
                };
                out.push(next);
                cursor = next;
            }
            Ok(out)
        }
        ScheduleKind::Cron => {
            let expr = spec.cron_expr.as_deref().unwrap_or_default();
            let cron = CronExpr::parse(expr)?;
            Ok(cron.preview_next_runs(now, limit))
        }
    }
}
