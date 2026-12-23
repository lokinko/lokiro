//! Canonical task priority tiers (`P0`-`P3`) mapped onto backwards-compatible integer weights.
//!
//! Higher numeric weights execute first (`P0 = 100 > P1 = 70 > P2 = 40 > P3 = 10`), matching
//! `TaskNode.priority: i32` descending order across the DAG compiler, SQLite store, and scheduler.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::model::LokiroError;

/// Canonical numeric weight for [`PriorityLevel::P0`] (Urgent / 紧急).
pub const PRIORITY_WEIGHT_P0: i32 = 100;
/// Canonical numeric weight for [`PriorityLevel::P1`] (High / 高).
pub const PRIORITY_WEIGHT_P1: i32 = 70;
/// Canonical numeric weight for [`PriorityLevel::P2`] (Medium / 中, UI default).
pub const PRIORITY_WEIGHT_P2: i32 = 40;
/// Canonical numeric weight for [`PriorityLevel::P3`] (Low / 低).
pub const PRIORITY_WEIGHT_P3: i32 = 10;

/// Minimum inclusive numeric weight bucket for [`PriorityLevel::P0`] (`priority >= 90`).
pub const PRIORITY_BUCKET_P0_MIN: i32 = 90;
/// Minimum inclusive numeric weight bucket for [`PriorityLevel::P1`] (`60..=89`).
pub const PRIORITY_BUCKET_P1_MIN: i32 = 60;
/// Minimum inclusive numeric weight bucket for [`PriorityLevel::P2`] (`30..=59`).
pub const PRIORITY_BUCKET_P2_MIN: i32 = 30;

/// Canonical metadata key storing `"P0" | "P1" | "P2" | "P3"` on `TaskNode.metadata`.
pub const PRIORITY_LEVEL_METADATA_KEY: &str = "priority_level";

/// Canonical four-tier priority level for tasks and To-Do items.
///
/// - `P0`: Urgent / 紧急 (canonical weight `100`, bucket `priority >= 90`)
/// - `P1`: High / 高 (canonical weight `70`, bucket `60..=89`)
/// - `P2`: Medium / 中, UI default (canonical weight `40`, bucket `30..=59`)
/// - `P3`: Low / 低 (canonical weight `10`, bucket `< 30`; legacy default `0` maps to `P3`)
///
/// Ordering reflects execution urgency (`P0 > P1 > P2 > P3`), matching numeric weight order
/// (`100 > 70 > 40 > 10`).
#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq, Hash, Default)]
pub enum PriorityLevel {
    P0,
    P1,
    #[default]
    P2,
    P3,
}

impl PriorityLevel {
    /// Returns all priority tiers from highest (`P0`) to lowest (`P3`).
    pub const fn all() -> [Self; 4] {
        [Self::P0, Self::P1, Self::P2, Self::P3]
    }

    /// Returns the canonical numeric weight for this tier.
    pub const fn weight(self) -> i32 {
        match self {
            Self::P0 => PRIORITY_WEIGHT_P0,
            Self::P1 => PRIORITY_WEIGHT_P1,
            Self::P2 => PRIORITY_WEIGHT_P2,
            Self::P3 => PRIORITY_WEIGHT_P3,
        }
    }

    /// Maps any legacy or fine-grained numeric `priority` into its canonical tier bucket:
    /// - `>= 90` => `P0`
    /// - `60..=89` => `P1`
    /// - `30..=59` => `P2`
    /// - `< 30` (including legacy default `0`) => `P3`
    pub const fn from_weight(priority: i32) -> Self {
        if priority >= PRIORITY_BUCKET_P0_MIN {
            Self::P0
        } else if priority >= PRIORITY_BUCKET_P1_MIN {
            Self::P1
        } else if priority >= PRIORITY_BUCKET_P2_MIN {
            Self::P2
        } else {
            Self::P3
        }
    }

    /// Returns the canonical uppercase string representation (`"P0"`..`"P3"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "P0",
            Self::P1 => "P1",
            Self::P2 => "P2",
            Self::P3 => "P3",
        }
    }

    /// Returns a concise English label for display and diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::P0 => "Urgent",
            Self::P1 => "High",
            Self::P2 => "Medium",
            Self::P3 => "Low",
        }
    }

    /// Reads an optional `"priority_level"` value from `TaskNode.metadata`.
    pub fn from_task_metadata(metadata: &Value) -> Option<Self> {
        metadata
            .as_object()
            .and_then(|map| map.get(PRIORITY_LEVEL_METADATA_KEY))
            .and_then(Value::as_str)
            .and_then(|raw| Self::from_str(raw).ok())
    }

    /// Writes `"priority_level": "P0"|"P1"|"P2"|"P3"` into `TaskNode.metadata`.
    ///
    /// If `metadata` is not currently a JSON object (e.g. `Value::Null`), initializes it to `{}`.
    pub fn write_to_task_metadata(self, metadata: &mut Value) {
        if !metadata.is_object() {
            *metadata = Value::Object(serde_json::Map::new());
        }
        if let Some(obj) = metadata.as_object_mut() {
            obj.insert(
                PRIORITY_LEVEL_METADATA_KEY.to_string(),
                Value::String(self.as_str().to_string()),
            );
        }
    }
}

impl Ord for PriorityLevel {
    fn cmp(&self, other: &Self) -> Ordering {
        self.weight().cmp(&other.weight())
    }
}

impl PartialOrd for PriorityLevel {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PriorityLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PriorityLevel {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "P0" => Ok(Self::P0),
            "P1" => Ok(Self::P1),
            "P2" => Ok(Self::P2),
            "P3" => Ok(Self::P3),
            other => Err(LokiroError::Validation(format!(
                "invalid PriorityLevel value: '{other}' (expected P0, P1, P2, or P3)"
            ))),
        }
    }
}

impl<'de> Deserialize<'de> for PriorityLevel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

/// Resolves an effective numeric priority weight from an optional explicit integer `priority`
/// and an optional canonical [`PriorityLevel`].
///
/// Explicit numeric `priority` takes precedence when provided (preserving legacy integer weights
/// and fine-grained intra-tier ordering); otherwise maps `priority_level` to its canonical weight
/// (`P0=100`, `P1=70`, `P2=40`, `P3=10`). Returns `None` when neither is supplied so callers can
/// apply their own default or inherit a parent task's priority.
pub fn resolve_priority_weight(
    priority: Option<i32>,
    priority_level: Option<PriorityLevel>,
) -> Option<i32> {
    priority.or_else(|| priority_level.map(PriorityLevel::weight))
}
