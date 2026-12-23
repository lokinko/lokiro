//! 100% ToS-compliant dynamic Antigravity model catalog discovery, TTL caching, and change fingerprinting.
//!
//! Strictly adheres to `docs/specs/03-runtime-anti-conflict-and-compliance.md`:
//! - Never extracts, reads, decrypts, or proxies IDE/CLI OAuth tokens, cookies, or credential files.
//! - Probes the official local Antigravity Language Server Connect RPC using only session-injected
//!   endpoint & CSRF header, optionally falls back to official `agy models` CLI or explicitly
//!   configured non-credential local catalog JSON files, and always falls back deterministically to
//!   [`ANTIGRAVITY_MODEL_PRESETS`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;

use lokiro_core::{ReasoningEffort, read_first_nonempty_json_str, sha256_hex};

use crate::adapter::find_binary_in_path;
use crate::antigravity::{
    ANTIGRAVITY_MODEL_PRESETS, ANTIGRAVITY_SUPPORTED_EFFORTS, AntigravityModelPreset,
    AntigravityModelTier, DEFAULT_ANTIGRAVITY_EFFORT, DEFAULT_ANTIGRAVITY_MODEL,
    FALLBACK_ANTIGRAVITY_NEON_MODEL, find_antigravity_model_preset, has_model_segment,
    infer_antigravity_tier_hint, infer_effort_from_model_suffix, is_connect_unimplemented_error,
    strip_antigravity_namespace, strip_antigravity_namespace_preserving_case,
};
use crate::project_discovery::LocalProjectDiscoveryPaths;
use crate::{TtlCache, non_empty_trimmed};

/// Default TTL for in-memory Antigravity model catalog caching.
pub const DEFAULT_ANTIGRAVITY_MODELS_CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_ANTIGRAVITY_MODELS_CACHE_ENTRIES: usize = 64;
const LS_MODELS_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const AGY_CLI_MODELS_TIMEOUT: Duration = Duration::from_secs(2);

const LS_MODEL_DISCOVERY_METHODS: &[(&str, &str)] = &[
    ("product.v1.ConversationService", "ListModels"),
    ("product.v1.ModelService", "ListModels"),
    ("product.v1.ConversationService", "GetModels"),
    ("product.v1.ConversationService", "GetCascadeModelConfigData"),
    ("product.v1.ConversationService", "GetModelConfig"),
    ("product.v1.ConversationService", "GetUserStatus"),
];

/// Owned dynamic model descriptor returned by Antigravity model discovery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AntigravityDiscoveredModel {
    pub id: String,
    pub label: String,
    pub tier: AntigravityModelTier,
    pub default_effort: ReasoningEffort,
    #[serde(default)]
    pub supported_efforts: Vec<ReasoningEffort>,
    #[serde(default)]
    pub is_abstract_tier: bool,
    #[serde(default)]
    pub map_to_tier_on_create: bool,
    #[serde(default)]
    pub dynamic_model_routing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_stable_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maps_to: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub deprecated: bool,
    pub source: String,
}

impl AntigravityDiscoveredModel {
    /// Converts a compile-time [`AntigravityModelPreset`] into an owned [`AntigravityDiscoveredModel`].
    pub fn from_preset(preset: &AntigravityModelPreset, source: &str) -> Self {
        let (maps_to, description) = default_maps_to_and_description(
            preset.id,
            preset.display_name,
            preset.tier,
            preset.default_effort,
            preset.is_abstract_tier,
            preset.map_to_tier_on_create,
        );
        Self {
            id: preset.id.to_string(),
            label: preset.display_name.to_string(),
            tier: preset.tier,
            default_effort: preset.default_effort,
            supported_efforts: ANTIGRAVITY_SUPPORTED_EFFORTS.to_vec(),
            is_abstract_tier: preset.is_abstract_tier,
            map_to_tier_on_create: preset.map_to_tier_on_create,
            dynamic_model_routing: preset.dynamic_model_routing,
            cache_stable_model_id: preset.cache_stable_model_id.map(ToString::to_string),
            description: Some(description),
            maps_to: Some(maps_to),
            aliases: preset.aliases.iter().map(|s| (*s).to_string()).collect(),
            is_default: preset.id == DEFAULT_ANTIGRAVITY_MODEL,
            deprecated: false,
            source: source.to_string(),
        }
    }

    /// Returns `true` if `query` matches this model's `id` or any of its `aliases`
    /// (case-insensitive, ignoring `antigravity/`, `antigravity:`, and `models/` prefixes).
    pub fn matches(&self, query: &str) -> bool {
        let Some(trimmed) = non_empty_trimmed(query) else {
            return false;
        };
        let q_lower = trimmed.to_ascii_lowercase();
        let q_stripped = strip_antigravity_namespace(&q_lower);
        let id_lower = self.id.to_ascii_lowercase();
        let id_stripped = strip_antigravity_namespace(&id_lower);
        if id_lower == q_lower || id_stripped == q_stripped {
            return true;
        }
        self.aliases.iter().any(|alias| {
            let a_lower = alias.to_ascii_lowercase();
            let a_stripped = strip_antigravity_namespace(&a_lower);
            a_lower == q_lower || a_stripped == q_stripped
        })
    }
}

/// Complete Antigravity model catalog snapshot with change fingerprint and provenance.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AntigravityModelCatalog {
    pub models: Vec<AntigravityDiscoveredModel>,
    pub default_model: String,
    pub default_effort: ReasoningEffort,
    pub source: String,
    pub refreshed_at: DateTime<Utc>,
    pub fingerprint: String,
    pub live_available: bool,
}

impl AntigravityModelCatalog {
    /// Builds the deterministic static fallback catalog from [`ANTIGRAVITY_MODEL_PRESETS`].
    pub fn static_fallback() -> Self {
        let models: Vec<AntigravityDiscoveredModel> = ANTIGRAVITY_MODEL_PRESETS
            .iter()
            .map(|preset| AntigravityDiscoveredModel::from_preset(preset, "static_fallback"))
            .collect();
        let default_model = DEFAULT_ANTIGRAVITY_MODEL.to_string();
        let default_effort = DEFAULT_ANTIGRAVITY_EFFORT;
        let fingerprint = compute_antigravity_models_fingerprint(&models, &default_model);
        Self {
            models,
            default_model,
            default_effort,
            source: "static_fallback".to_string(),
            refreshed_at: Utc::now(),
            fingerprint,
            live_available: false,
        }
    }

    /// Looks up a discovered model by `id` or any alias.
    pub fn find_model(&self, model: &str) -> Option<&AntigravityDiscoveredModel> {
        self.models.iter().find(|m| m.matches(model))
    }
}

/// Returns the effective TTL for Antigravity model catalog caching, respecting
/// `LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS` (`0` disables caching; default `30s`).
pub fn antigravity_models_cache_ttl() -> Duration {
    if let Ok(raw) = std::env::var("LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return Duration::from_secs(secs);
    }
    DEFAULT_ANTIGRAVITY_MODELS_CACHE_TTL
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AntigravityModelsCacheKey {
    ls_base_url: Option<String>,
    csrf_token_hash: Option<String>,
    local_paths: Option<LocalProjectDiscoveryPaths>,
}

fn antigravity_models_cache() -> &'static TtlCache<AntigravityModelsCacheKey, AntigravityModelCatalog> {
    static CACHE: OnceLock<TtlCache<AntigravityModelsCacheKey, AntigravityModelCatalog>> =
        OnceLock::new();
    CACHE.get_or_init(|| TtlCache::new(MAX_ANTIGRAVITY_MODELS_CACHE_ENTRIES))
}

/// Clears all cached Antigravity model catalog snapshots.
pub fn invalidate_antigravity_models_cache() {
    antigravity_models_cache().clear();
}

#[derive(Serialize)]
struct FingerprintModelEntry<'a> {
    id: &'a str,
    label: &'a str,
    tier: AntigravityModelTier,
    default_effort: ReasoningEffort,
    is_default: bool,
    deprecated: bool,
}

#[derive(Serialize)]
struct FingerprintPayload<'a> {
    default_model: &'a str,
    models: Vec<FingerprintModelEntry<'a>>,
}

/// Computes a deterministic SHA-256 fingerprint over ordered
/// `(id, label, tier, default_effort, is_default, deprecated)` entries plus `default_model`.
pub fn compute_antigravity_models_fingerprint(
    models: &[AntigravityDiscoveredModel],
    default_model: &str,
) -> String {
    let payload = FingerprintPayload {
        default_model,
        models: models
            .iter()
            .map(|m| FingerprintModelEntry {
                id: m.id.as_str(),
                label: m.label.as_str(),
                tier: m.tier,
                default_effort: m.default_effort,
                is_default: m.is_default,
                deprecated: m.deprecated,
            })
            .collect(),
    };
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    format!("sha256:{}", sha256_hex(&bytes))
}

fn normalize_ls_base_url(raw: &str) -> Option<String> {
    let trimmed = non_empty_trimmed(raw)?;
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.trim_end_matches('/').to_string())
    } else {
        Some(format!("http://{}", trimmed.trim_end_matches('/')))
    }
}

fn default_maps_to_and_description(
    id: &str,
    label: &str,
    tier: AntigravityModelTier,
    default_effort: ReasoningEffort,
    is_abstract_tier: bool,
    map_to_tier_on_create: bool,
) -> (String, String) {
    let tier_str = tier.as_str();
    if is_abstract_tier {
        let target_text = match tier_str {
            "pro" => "gemini-4-hydrogen-tiered-xhigh (server pro tier)",
            "flash" => "gemini-4-hydrogen-tiered-high (server flash tier)",
            "flash_lite" => "gemini-3.5-flash-lite (Gemini 3.5 Flash Lite)",
            _ => tier_str,
        };
        (
            target_text.to_string(),
            format!(
                "{label} (default effort: {}); server-managed '{tier_str}' tier routes to {target_text}",
                default_effort.as_str()
            ),
        )
    } else if map_to_tier_on_create {
        (
            format!("{tier_str} (Conversation) / {id} (CLI)"),
            format!(
                "{label} (default effort: {}); ConversationService maps to '{tier_str}' tier and CLI uses '{id}'",
                default_effort.as_str()
            ),
        )
    } else {
        let fallback_chain = if tier == AntigravityModelTier::Pro && id != FALLBACK_ANTIGRAVITY_NEON_MODEL {
            format!("{FALLBACK_ANTIGRAVITY_NEON_MODEL} -> pro")
        } else {
            tier_str.to_string()
        };
        (
            format!("{id} (fallback -> {fallback_chain})"),
            format!(
                "{label} (default effort: {}); sends concrete model ID '{id}' directly and falls back to {fallback_chain} only if rejected",
                default_effort.as_str()
            ),
        )
    }
}

fn parse_effort_str(raw: &str) -> Option<ReasoningEffort> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "minimal" | "min" | "none" => Some(ReasoningEffort::Minimal),
        "low" => Some(ReasoningEffort::Low),
        "medium" | "med" | "normal" | "balanced" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" | "x_high" | "x-high" | "extra_high" | "extra-high" | "very_high" => {
            Some(ReasoningEffort::XHigh)
        }
        "max" | "maximum" => Some(ReasoningEffort::Max),
        _ => lower.parse::<ReasoningEffort>().ok(),
    }
}

fn parse_tier_str(raw: &str) -> Option<AntigravityModelTier> {
    let lower = raw.trim().to_ascii_lowercase();
    if let Ok(tier) = lower.parse::<AntigravityModelTier>() {
        return Some(tier);
    }
    match lower.as_str() {
        "tier_pro" | "model_tier_pro" => Some(AntigravityModelTier::Pro),
        "tier_flash" | "model_tier_flash" => Some(AntigravityModelTier::Flash),
        "tier_flash_lite" | "model_tier_flash_lite" => Some(AntigravityModelTier::FlashLite),
        _ => None,
    }
}

fn is_placeholder_id(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    let stripped = strip_antigravity_namespace(&lower);
    stripped.starts_with("model_placeholder_")
}

fn is_enum_alias_id(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("model_alias_") || lower.starts_with("model_placeholder_")
}

fn push_unique_alias(aliases: &mut Vec<String>, candidate: &str, canonical_id: &str) {
    let Some(trimmed) = non_empty_trimmed(candidate) else {
        return;
    };
    if trimmed.eq_ignore_ascii_case(canonical_id) {
        return;
    }
    if !aliases.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed)) {
        aliases.push(trimmed.to_string());
    }
}

fn humanize_model_id(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.is_empty() || is_placeholder_id(trimmed) || is_enum_alias_id(trimmed) {
        return trimmed.to_string();
    }
    if trimmed.contains(' ') {
        return trimmed.to_string();
    }
    let parts: Vec<&str> = trimmed.split(['-', '_']).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return trimmed.to_string();
    }
    let mut words = Vec::with_capacity(parts.len());
    let mut effort_suffix: Option<&'static str> = None;
    for (idx, part) in parts.iter().enumerate() {
        let lower = part.to_ascii_lowercase();
        if idx + 1 == parts.len() && parts.len() > 1 {
            effort_suffix = match lower.as_str() {
                "xhigh" => Some("XHigh"),
                "high" => Some("High"),
                "medium" => Some("Medium"),
                "low" => Some("Low"),
                "minimal" => Some("Minimal"),
                "max" => Some("Max"),
                _ => None,
            };
            if effort_suffix.is_some() {
                continue;
            }
        }
        let word = match lower.as_str() {
            "gpt" => "GPT".to_string(),
            "ai" => "AI".to_string(),
            "pro" => "Pro".to_string(),
            "xhigh" => "XHigh".to_string(),
            _ => {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        };
        if !word.is_empty() {
            words.push(word);
        }
    }
    let base = words.join(" ");
    match effort_suffix {
        Some(eff) if !base.is_empty() => format!("{base} ({eff})"),
        _ if !base.is_empty() => base,
        _ => trimmed.to_string(),
    }
}

fn infer_cache_stable_id(
    id: &str,
    tier: AntigravityModelTier,
    preset: Option<&'static AntigravityModelPreset>,
    is_abstract_tier: bool,
    dynamic_routing: bool,
    explicit: Option<String>,
) -> Option<String> {
    if explicit.is_some() {
        return explicit;
    }
    if let Some(p) = preset {
        return p.cache_stable_model_id.map(ToString::to_string);
    }
    let lower = id.to_ascii_lowercase();
    if is_abstract_tier {
        return match tier {
            AntigravityModelTier::Pro => Some(FALLBACK_ANTIGRAVITY_NEON_MODEL.to_string()),
            AntigravityModelTier::Flash => Some("gemini-3.8-flash-high".to_string()),
            AntigravityModelTier::FlashLite => Some("flash_lite".to_string()),
        };
    }
    if dynamic_routing || has_model_segment(&lower, "orchestrator") {
        let stable = match tier {
            AntigravityModelTier::Flash => "gemini-3.8-flash-high",
            AntigravityModelTier::FlashLite => "flash_lite",
            AntigravityModelTier::Pro => {
                if has_model_segment(&lower, "helium") {
                    "gemini-4-helium-high"
                } else if has_model_segment(&lower, "hydrogen") {
                    "gemini-4-hydrogen-high"
                } else if has_model_segment(&lower, "carbon") {
                    "gemini-4-carbon-high"
                } else if has_model_segment(&lower, "argon") {
                    "gemini-4-argon-high"
                } else {
                    FALLBACK_ANTIGRAVITY_NEON_MODEL
                }
            }
        };
        return Some(stable.to_string());
    }
    Some(id.to_string())
}

fn extract_model_or_alias(val: &Value) -> (Option<String>, Option<String>) {
    match val {
        Value::String(s) => (non_empty_trimmed(s).map(ToString::to_string), None),
        Value::Object(_) => {
            let model = read_first_nonempty_json_str(
                val,
                &["model", "modelId", "model_id", "id", "name"],
            );
            let alias = read_first_nonempty_json_str(val, &["alias", "modelAlias", "model_alias"]);
            (model, alias)
        }
        _ => (None, None),
    }
}

fn extract_default_model_hint(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    for key in [
        "defaultModel",
        "default_model",
        "defaultModelId",
        "default_model_id",
        "selectedModel",
        "selected_model",
    ] {
        if let Some(v) = obj.get(key) {
            let (m, a) = extract_model_or_alias(v);
            if let Some(chosen) = choose_preferred_id(None, m.as_deref(), a.as_deref(), None) {
                return Some(chosen);
            }
        }
    }
    for key in ["defaultOverrideModelConfig", "default_override_model_config"] {
        if let Some(cfg) = obj.get(key) {
            let nested = cfg.get("modelOrAlias").or_else(|| cfg.get("model_or_alias")).unwrap_or(cfg);
            let (m, a) = extract_model_or_alias(nested);
            if let Some(chosen) = choose_preferred_id(None, m.as_deref(), a.as_deref(), None) {
                return Some(chosen);
            }
        }
    }
    for container_key in [
        "cascadeModelConfigData",
        "cascade_model_config_data",
        "userStatus",
        "user_status",
        "modelConfig",
        "model_config",
        "config",
        "data",
        "result",
        "response",
    ] {
        if let Some(child) = obj.get(container_key)
            && let Some(found) = extract_default_model_hint(child)
        {
            return Some(found);
        }
    }
    None
}

fn extract_default_override_config(val: &Value) -> Option<&Value> {
    let obj = val.as_object()?;
    for key in ["defaultOverrideModelConfig", "default_override_model_config"] {
        if let Some(cfg) = obj.get(key)
            && cfg.is_object()
        {
            return Some(cfg);
        }
    }
    for container_key in [
        "cascadeModelConfigData",
        "cascade_model_config_data",
        "userStatus",
        "user_status",
        "modelConfig",
        "model_config",
        "config",
        "data",
        "result",
        "response",
    ] {
        if let Some(child) = obj.get(container_key)
            && let Some(found) = extract_default_override_config(child)
        {
            return Some(found);
        }
    }
    None
}

fn choose_preferred_id(
    explicit_id: Option<&str>,
    moa_model: Option<&str>,
    moa_alias: Option<&str>,
    name_fallback: Option<&str>,
) -> Option<String> {
    let candidates = [explicit_id, moa_model, moa_alias, name_fallback];
    // 1. Canonicalize known presets when any explicit/modelOrAlias candidate matches a static preset.
    for cand in candidates.into_iter().flatten() {
        if let Some(trimmed) = non_empty_trimmed(cand)
            && let Some(preset) = find_antigravity_model_preset(trimmed)
        {
            return Some(preset.id.to_string());
        }
    }

    // 2. Prefer a concrete non-placeholder/non-enum ID if available over opaque placeholders.
    let raw_primary = [explicit_id, moa_model, moa_alias, name_fallback]
        .into_iter()
        .flatten()
        .filter_map(non_empty_trimmed)
        .find(|c| !is_enum_alias_id(c))
        .or_else(|| {
            [explicit_id, moa_model, moa_alias, name_fallback]
                .into_iter()
                .flatten()
                .find_map(non_empty_trimmed)
        })?;

    let clean = strip_antigravity_namespace_preserving_case(raw_primary).trim();
    if clean.is_empty() {
        Some(raw_primary.to_string())
    } else {
        Some(clean.to_string())
    }
}

fn parse_single_model_item(item: &Value, source: &str) -> Option<AntigravityDiscoveredModel> {
    if let Some(raw_str) = item.as_str() {
        let trimmed = non_empty_trimmed(raw_str)?;
        if let Some(preset) = find_antigravity_model_preset(trimmed) {
            let mut m = AntigravityDiscoveredModel::from_preset(preset, source);
            m.is_default = false;
            push_unique_alias(&mut m.aliases, trimmed, &m.id);
            return Some(m);
        }
        let clean = strip_antigravity_namespace_preserving_case(trimmed).trim();
        let id = if clean.is_empty() { trimmed } else { clean }.to_string();
        let label = humanize_model_id(&id);
        let tier = infer_antigravity_tier_hint(&id).unwrap_or(AntigravityModelTier::Pro);
        let default_effort =
            infer_effort_from_model_suffix(&id).unwrap_or_else(|| tier.default_effort());
        let is_abstract_tier = matches!(id.to_ascii_lowercase().as_str(), "pro" | "flash" | "flash_lite");
        let dynamic_model_routing =
            is_abstract_tier || has_model_segment(&id.to_ascii_lowercase(), "orchestrator");
        let cache_stable_model_id =
            infer_cache_stable_id(&id, tier, None, is_abstract_tier, dynamic_model_routing, None);
        let (maps_to, description) = default_maps_to_and_description(
            &id,
            &label,
            tier,
            default_effort,
            is_abstract_tier,
            is_abstract_tier,
        );
        let mut aliases = Vec::new();
        push_unique_alias(&mut aliases, trimmed, &id);
        return Some(AntigravityDiscoveredModel {
            id,
            label,
            tier,
            default_effort,
            supported_efforts: ANTIGRAVITY_SUPPORTED_EFFORTS.to_vec(),
            is_abstract_tier,
            map_to_tier_on_create: is_abstract_tier,
            dynamic_model_routing,
            cache_stable_model_id,
            description: Some(description),
            maps_to: Some(maps_to),
            aliases,
            is_default: false,
            deprecated: false,
            source: source.to_string(),
        });
    }

    let obj = item.as_object()?;
    if obj.get("disabled").and_then(Value::as_bool) == Some(true)
        || obj.get("hidden").and_then(Value::as_bool) == Some(true)
        || obj.get("available").and_then(Value::as_bool) == Some(false)
        || obj.get("enabled").and_then(Value::as_bool) == Some(false)
    {
        return None;
    }

    let explicit_id = read_first_nonempty_json_str(item, &["id", "modelId", "model_id", "model"]);
    let moa_val = obj.get("modelOrAlias").or_else(|| obj.get("model_or_alias"));
    let (moa_model, moa_alias) = moa_val.map(extract_model_or_alias).unwrap_or((None, None));
    let name_field = read_first_nonempty_json_str(item, &["name"]);

    let id = choose_preferred_id(
        explicit_id.as_deref(),
        moa_model.as_deref(),
        moa_alias.as_deref(),
        name_field.as_deref(),
    )?;

    let preset = find_antigravity_model_preset(&id);

    let label = read_first_nonempty_json_str(
        item,
        &["label", "displayName", "display_name", "title", "friendlyName", "friendly_name"],
    )
    .or_else(|| preset.map(|p| p.display_name.to_string()))
    .unwrap_or_else(|| humanize_model_id(&id));

    let explicit_tier = read_first_nonempty_json_str(
        item,
        &["tier", "mapped_tier", "mappedTier", "modelTier", "model_tier"],
    )
    .and_then(|s| parse_tier_str(&s));

    let explicit_effort = read_first_nonempty_json_str(
        item,
        &[
            "default_effort",
            "defaultEffort",
            "effort",
            "reasoningEffort",
            "reasoning_effort",
        ],
    )
    .and_then(|s| parse_effort_str(&s));

    let tier = explicit_tier
        .or_else(|| preset.map(|p| p.tier))
        .or_else(|| {
            if is_placeholder_id(&id) {
                infer_antigravity_tier_hint(&label).or_else(|| infer_antigravity_tier_hint(&id))
            } else {
                infer_antigravity_tier_hint(&id).or_else(|| infer_antigravity_tier_hint(&label))
            }
        })
        .unwrap_or_else(|| AntigravityModelTier::from_effort(explicit_effort));

    let default_effort = explicit_effort
        .or_else(|| preset.map(|p| p.default_effort))
        .or_else(|| infer_effort_from_model_suffix(&id))
        .or_else(|| infer_effort_from_model_suffix(&label))
        .unwrap_or_else(|| tier.default_effort());

    let mut supported_efforts = Vec::new();
    for key in [
        "supported_efforts",
        "supportedEfforts",
        "efforts",
        "reasoningEfforts",
        "reasoning_efforts",
    ] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for entry in arr {
                if let Some(eff) = entry.as_str().and_then(parse_effort_str)
                    && !supported_efforts.contains(&eff)
                {
                    supported_efforts.push(eff);
                }
            }
            if !supported_efforts.is_empty() {
                break;
            }
        }
    }
    if supported_efforts.is_empty() {
        supported_efforts = ANTIGRAVITY_SUPPORTED_EFFORTS.to_vec();
    } else if !supported_efforts.contains(&default_effort) {
        supported_efforts.push(default_effort);
    }

    let id_lower = id.to_ascii_lowercase();
    let kind_is_tier = read_first_nonempty_json_str(item, &["kind"])
        .is_some_and(|k| k.eq_ignore_ascii_case("tier"));
    let is_abstract_tier = obj
        .get("is_abstract_tier")
        .or_else(|| obj.get("isAbstractTier"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            kind_is_tier
                || preset.is_some_and(|p| p.is_abstract_tier)
                || matches!(id_lower.as_str(), "pro" | "flash" | "flash_lite")
        });

    let map_to_tier_on_create = obj
        .get("map_to_tier_on_create")
        .or_else(|| obj.get("mapToTierOnCreate"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| preset.map_or(is_abstract_tier, |p| p.map_to_tier_on_create));

    let dynamic_model_routing = obj
        .get("dynamic_model_routing")
        .or_else(|| obj.get("dynamicModelRouting"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            preset.map_or_else(
                || is_abstract_tier || has_model_segment(&id_lower, "orchestrator"),
                |p| p.dynamic_model_routing,
            )
        });

    let explicit_stable =
        read_first_nonempty_json_str(item, &["cache_stable_model_id", "cacheStableModelId"]);
    let cache_stable_model_id = infer_cache_stable_id(
        &id,
        tier,
        preset,
        is_abstract_tier,
        dynamic_model_routing,
        explicit_stable,
    );

    let (default_maps_to, default_desc) = default_maps_to_and_description(
        &id,
        &label,
        tier,
        default_effort,
        is_abstract_tier,
        map_to_tier_on_create,
    );
    let description =
        read_first_nonempty_json_str(item, &["description", "summary", "subtitle"])
            .or(Some(default_desc));
    let maps_to =
        read_first_nonempty_json_str(item, &["maps_to", "mapsTo"]).or(Some(default_maps_to));

    let mut aliases = Vec::new();
    if let Some(p) = preset {
        for a in p.aliases {
            push_unique_alias(&mut aliases, a, &id);
        }
    }
    for cand in [
        explicit_id.as_deref(),
        moa_model.as_deref(),
        moa_alias.as_deref(),
        name_field.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        push_unique_alias(&mut aliases, cand, &id);
    }
    if let Some(arr) = obj.get("aliases").and_then(Value::as_array) {
        for entry in arr {
            if let Some(s) = entry.as_str() {
                push_unique_alias(&mut aliases, s, &id);
            }
        }
    }

    let is_default = obj
        .get("is_default")
        .or_else(|| obj.get("isDefault"))
        .or_else(|| obj.get("default"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let deprecated = obj
        .get("deprecated")
        .or_else(|| obj.get("isDeprecated"))
        .or_else(|| obj.get("is_deprecated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Some(AntigravityDiscoveredModel {
        id,
        label,
        tier,
        default_effort,
        supported_efforts,
        is_abstract_tier,
        map_to_tier_on_create,
        dynamic_model_routing,
        cache_stable_model_id,
        description,
        maps_to,
        aliases,
        is_default,
        deprecated,
        source: source.to_string(),
    })
}

fn merge_discovered_model(
    by_id: &mut HashMap<String, usize>,
    out: &mut Vec<AntigravityDiscoveredModel>,
    incoming: AntigravityDiscoveredModel,
) {
    let key = incoming.id.to_ascii_lowercase();
    if let Some(&idx) = by_id.get(&key) {
        let existing = &mut out[idx];
        existing.is_default |= incoming.is_default;
        existing.deprecated &= incoming.deprecated;
        if existing.label.eq_ignore_ascii_case(&existing.id)
            && !incoming.label.eq_ignore_ascii_case(&incoming.id)
        {
            existing.label = incoming.label;
        }
        if existing.description.is_none() && incoming.description.is_some() {
            existing.description = incoming.description;
        }
        if existing.maps_to.is_none() && incoming.maps_to.is_some() {
            existing.maps_to = incoming.maps_to;
        }
        for alias in incoming.aliases {
            push_unique_alias(&mut existing.aliases, &alias, &existing.id);
        }
    } else {
        by_id.insert(key, out.len());
        out.push(incoming);
    }
}

fn extract_model_arrays<'a>(val: &'a Value, out: &mut Vec<&'a Value>) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                out.push(item);
            }
        }
        Value::Object(map) => {
            let mut found_list = false;
            for list_key in [
                "models",
                "items",
                "availableModels",
                "available_models",
                "clientModelConfigs",
                "client_model_configs",
                "cascadeModelConfigs",
                "cascade_model_configs",
                "modelOptions",
                "model_options",
                "modelConfigs",
                "model_configs",
            ] {
                if let Some(Value::Array(arr)) = map.get(list_key)
                    && !arr.is_empty()
                {
                    for item in arr {
                        out.push(item);
                    }
                    found_list = true;
                }
            }
            if !found_list
                && let Some(Value::Array(arr)) = map.get("data")
                && !arr.is_empty()
            {
                for item in arr {
                    out.push(item);
                }
                found_list = true;
            }

            if !found_list {
                for nested_key in [
                    "cascadeModelConfigData",
                    "cascade_model_config_data",
                    "userStatus",
                    "user_status",
                    "modelConfig",
                    "model_config",
                    "config",
                    "data",
                    "result",
                    "response",
                ] {
                    if let Some(child) = map.get(nested_key) {
                        extract_model_arrays(child, out);
                    }
                }
            }
        }
        _ => {}
    }
}

fn parse_antigravity_models_response_with_source(
    payload: &Value,
    source: &str,
) -> Vec<AntigravityDiscoveredModel> {
    let mut raw_items = Vec::new();
    extract_model_arrays(payload, &mut raw_items);

    let default_hint = extract_default_model_hint(payload);

    let mut by_id = HashMap::new();
    let mut results = Vec::new();
    for item in raw_items {
        if let Some(model) = parse_single_model_item(item, source) {
            merge_discovered_model(&mut by_id, &mut results, model);
        }
    }

    // If no list was present, fall back to single `defaultOverrideModelConfig` (preserving its
    // label/tier/effort metadata) or `defaultModel` hint entry.
    if results.is_empty() {
        if let Some(cfg) = extract_default_override_config(payload)
            && let Some(mut single) = parse_single_model_item(cfg, source)
        {
            single.is_default = true;
            results.push(single);
        } else if let Some(ref hint) = default_hint
            && let Some(mut single) = parse_single_model_item(&Value::String(hint.clone()), source)
        {
            single.is_default = true;
            results.push(single);
        }
    }

    if let Some(ref hint) = default_hint
        && !results.iter().any(|m| m.is_default)
        && let Some(matched) = results.iter_mut().find(|m| m.matches(hint))
    {
        matched.is_default = true;
    }

    results
}

/// Parses flexible Antigravity Language Server / CLI / local config JSON responses into owned
/// [`AntigravityDiscoveredModel`] entries.
///
/// Supports `models`, `items`, `availableModels`, `clientModelConfigs`, `cascadeModelConfigs`,
/// `cascadeModelConfigData.clientModelConfigs`, `userStatus.cascadeModelConfigData`,
/// `modelOptions`, `defaultOverrideModelConfig`, and `modelOrAlias` payload shapes.
pub fn parse_antigravity_models_response(payload: &Value) -> Vec<AntigravityDiscoveredModel> {
    parse_antigravity_models_response_with_source(payload, "antigravity_ls")
}

fn looks_like_cli_model_id(token: &str) -> bool {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    if !trimmed.as_bytes()[0].is_ascii_alphanumeric()
        || trimmed.ends_with('-')
        || trimmed.ends_with(':')
    {
        return false;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':'))
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "id" | "model" | "models" | "name" | "label" | "tier" | "usage" | "error" | "options"
            | "commands" | "available"
    ) || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return false;
    }
    let stripped = strip_antigravity_namespace(&lower);
    matches!(stripped, "pro" | "flash" | "flash_lite" | "flash-lite")
        || stripped.starts_with("gemini-")
        || stripped.starts_with("claude-")
        || stripped.starts_with("gpt-")
        || stripped.starts_with("codex/")
        || stripped.starts_with("model_placeholder_")
        || stripped.starts_with("model_alias_")
        || (stripped.contains('-') && stripped.chars().any(|c| c.is_ascii_alphabetic()))
}

fn strip_default_marker_case_insensitive(raw: &str) -> String {
    let mut out = raw.to_string();
    loop {
        let lower = out.to_ascii_lowercase();
        let found = lower
            .find("(default)")
            .map(|i| (i, "(default)".len()))
            .or_else(|| lower.find("[default]").map(|i| (i, "[default]".len())));
        match found {
            Some((start, len)) => out.replace_range(start..start + len, ""),
            None => break,
        }
    }
    out
}

/// Parses output from `agy models --json` or plain-text `agy models`.
pub fn parse_agy_cli_models_output(output: &str) -> Vec<AntigravityDiscoveredModel> {
    let cleaned = output.strip_prefix('\u{feff}').unwrap_or(output).trim();
    if cleaned.is_empty() {
        return Vec::new();
    }
    if let Ok(val) = serde_json::from_str::<Value>(cleaned) {
        return parse_antigravity_models_response_with_source(&val, "agy_cli");
    }

    let mut by_id = HashMap::new();
    let mut results = Vec::new();
    for raw_line in cleaned.lines() {
        let mut line = raw_line.trim();
        if line.is_empty()
            || line.chars().all(|c| matches!(c, '-' | '=' | '─' | '═' | '|' | '+' | ' '))
            || line.to_ascii_lowercase().starts_with("available models")
        {
            continue;
        }
        let mut is_default = false;
        if let Some(rest) = line.strip_prefix('*') {
            is_default = true;
            line = rest.trim();
        } else if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("• ")) {
            line = rest.trim();
        }

        let lower_line = line.to_ascii_lowercase();
        if lower_line.contains("(default)") || lower_line.contains("[default]") {
            is_default = true;
        }

        let pipe_trimmed = line.trim_matches('|').trim();
        let (id_part, label_part) = if let Some((l, r)) = pipe_trimmed.split_once('\t') {
            (l.trim(), Some(r.trim()))
        } else if let Some((l, r)) = pipe_trimmed.split_once('|') {
            (l.trim(), Some(r.trim()))
        } else if let Some((l, r)) = pipe_trimmed.split_once("  ") {
            (l.trim(), Some(r.trim()))
        } else if let Some((l, r)) = pipe_trimmed.split_once(" - ") {
            (l.trim(), Some(r.trim()))
        } else {
            let mut parts = pipe_trimmed.split_whitespace();
            let first = parts.next().unwrap_or("");
            let rest: Vec<&str> = parts.collect();
            let label = (!rest.is_empty()).then(|| rest.join(" "));
            if !looks_like_cli_model_id(first) {
                continue;
            }
            let cleaned_label = label
                .map(|s| strip_default_marker_case_insensitive(&s).trim().to_string())
                .filter(|s| !s.is_empty());
            let mut item_json = json!({ "id": first, "isDefault": is_default });
            if let Some(lbl) = cleaned_label {
                item_json["label"] = json!(lbl);
            }
            if let Some(model) = parse_single_model_item(&item_json, "agy_cli") {
                merge_discovered_model(&mut by_id, &mut results, model);
            }
            continue;
        };

        if !looks_like_cli_model_id(id_part) {
            continue;
        }
        let cleaned_label = label_part
            .map(|s| {
                strip_default_marker_case_insensitive(s)
                    .trim_matches(|c: char| c.is_whitespace() || c == '|')
                    .to_string()
            })
            .filter(|s| !s.is_empty());

        let mut item_json = json!({ "id": id_part, "isDefault": is_default });
        if let Some(lbl) = cleaned_label {
            item_json["label"] = json!(lbl);
        }
        if let Some(model) = parse_single_model_item(&item_json, "agy_cli") {
            merge_discovered_model(&mut by_id, &mut results, model);
        }
    }
    results
}

fn build_live_catalog(
    mut discovered: Vec<AntigravityDiscoveredModel>,
    source: &str,
) -> AntigravityModelCatalog {
    // Always preserve server-managed tier aliases (`pro`, `flash`, `flash_lite`).
    for preset in ANTIGRAVITY_MODEL_PRESETS.iter().filter(|p| p.is_abstract_tier) {
        let already_present = discovered
            .iter()
            .any(|m| m.id.eq_ignore_ascii_case(preset.id));
        if !already_present {
            let mut tier_model = AntigravityDiscoveredModel::from_preset(preset, "static_fallback");
            tier_model.is_default = false;
            discovered.push(tier_model);
        }
    }

    let default_idx = discovered
        .iter()
        .position(|m| m.is_default && !m.deprecated)
        .or_else(|| {
            discovered
                .iter()
                .position(|m| !m.deprecated && m.id.eq_ignore_ascii_case(DEFAULT_ANTIGRAVITY_MODEL))
        })
        .or_else(|| discovered.iter().position(|m| !m.deprecated && !m.is_abstract_tier))
        .or_else(|| discovered.iter().position(|m| !m.deprecated))
        .or_else(|| (!discovered.is_empty()).then_some(0));

    for model in &mut discovered {
        model.is_default = false;
    }

    let (default_model, default_effort) = if let Some(idx) = default_idx {
        discovered[idx].is_default = true;
        (discovered[idx].id.clone(), discovered[idx].default_effort)
    } else {
        (DEFAULT_ANTIGRAVITY_MODEL.to_string(), DEFAULT_ANTIGRAVITY_EFFORT)
    };

    let fingerprint = compute_antigravity_models_fingerprint(&discovered, &default_model);
    AntigravityModelCatalog {
        models: discovered,
        default_model,
        default_effort,
        source: source.to_string(),
        refreshed_at: Utc::now(),
        fingerprint,
        live_available: true,
    }
}

async fn probe_ls_models_rpc(base_url: &str, csrf_token: &str) -> Vec<AntigravityDiscoveredModel> {
    let client = crate::local_http_client();
    let empty_body = json!({});

    for (service, method) in LS_MODEL_DISCOVERY_METHODS {
        let url = format!("{base_url}/{service}/{method}");
        let resp = match client
            .post(&url)
            .timeout(LS_MODELS_REQUEST_TIMEOUT)
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("x-antigravity-csrf-token", csrf_token)
            .json(&empty_body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => break,
        };

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            if let Ok(val) = serde_json::from_str::<Value>(&text) {
                let parsed = parse_antigravity_models_response_with_source(&val, "antigravity_ls");
                if !parsed.is_empty() {
                    return parsed;
                }
            }
            continue;
        }
        if is_connect_unimplemented_error(status, &text)
            || matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY)
        {
            continue;
        }
        break;
    }

    Vec::new()
}

enum AgyCliProbeResult {
    Models(Vec<AntigravityDiscoveredModel>),
    JsonFlagUnsupported,
    UnavailableOrTimedOut,
}

async fn run_agy_models_command(agy_path: &Path, args: &[&str]) -> AgyCliProbeResult {
    let fut = Command::new(agy_path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();

    match tokio::time::timeout(AGY_CLI_MODELS_TIMEOUT, fut).await {
        Ok(Ok(out)) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            AgyCliProbeResult::Models(parse_agy_cli_models_output(&stdout))
        }
        Ok(Ok(out)) => {
            let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
            let combined = format!("{stderr}\n{stdout}");
            if combined.contains("--json")
                && (combined.contains("unknown")
                    || combined.contains("unexpected")
                    || combined.contains("unrecognized")
                    || combined.contains("invalid"))
            {
                AgyCliProbeResult::JsonFlagUnsupported
            } else {
                AgyCliProbeResult::UnavailableOrTimedOut
            }
        }
        _ => AgyCliProbeResult::UnavailableOrTimedOut,
    }
}

async fn probe_agy_cli_models() -> Vec<AntigravityDiscoveredModel> {
    let Some(agy_path) = tokio::task::spawn_blocking(|| find_binary_in_path("agy"))
        .await
        .ok()
        .flatten()
    else {
        return Vec::new();
    };

    match run_agy_models_command(&agy_path, &["models", "--json"]).await {
        AgyCliProbeResult::Models(models) if !models.is_empty() => return models,
        AgyCliProbeResult::JsonFlagUnsupported => {}
        AgyCliProbeResult::Models(_) | AgyCliProbeResult::UnavailableOrTimedOut => {
            return Vec::new();
        }
    }

    match run_agy_models_command(&agy_path, &["models"]).await {
        AgyCliProbeResult::Models(models) => models,
        _ => Vec::new(),
    }
}

fn scan_local_model_catalog_files_sync(files: Vec<PathBuf>) -> Vec<AntigravityDiscoveredModel> {
    let mut by_id = HashMap::new();
    let mut results = Vec::new();
    for path in files {
        if !path.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let cleaned = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let Ok(val) = serde_json::from_str::<Value>(cleaned) else {
            continue;
        };
        for model in parse_antigravity_models_response_with_source(&val, "local_config") {
            merge_discovered_model(&mut by_id, &mut results, model);
        }
        if !results.is_empty() {
            break;
        }
    }
    results
}

async fn probe_local_model_catalogs(
    local_paths: &LocalProjectDiscoveryPaths,
) -> Vec<AntigravityDiscoveredModel> {
    let files = local_paths.antigravity_model_catalog_files();
    if files.is_empty() {
        return Vec::new();
    }
    tokio::task::spawn_blocking(move || scan_local_model_catalog_files_sync(files))
        .await
        .unwrap_or_default()
}

/// Discovers the current Antigravity model catalog across compliant sources with TTL caching:
/// 1. Primary: Official Antigravity Language Server Connect RPC (`ListModels` / `GetModels` /
///    `GetCascadeModelConfigData` / `GetModelConfig` / `GetUserStatus`).
/// 2. Optional CLI: `agy models --json` / `agy models` if `agy` is on `PATH`.
/// 3. Optional Local Metadata: Non-credential model catalog JSON files under `local_paths`
///    (skipped completely when `local_paths` is `None` for 100% test isolation).
/// 4. Deterministic Fallback: Compile-time [`ANTIGRAVITY_MODEL_PRESETS`] (`source = "static_fallback"`,
///    `live_available = false`).
pub async fn discover_antigravity_models(
    ls_base_url: Option<&str>,
    csrf_token: Option<&str>,
    local_paths: Option<&LocalProjectDiscoveryPaths>,
    force_refresh: bool,
) -> AntigravityModelCatalog {
    let norm_base_url = ls_base_url.and_then(normalize_ls_base_url);
    let norm_csrf = csrf_token.and_then(non_empty_trimmed);
    let ttl = antigravity_models_cache_ttl();

    let cache_key = AntigravityModelsCacheKey {
        ls_base_url: norm_base_url.clone(),
        csrf_token_hash: norm_csrf.map(|t| sha256_hex(t.as_bytes())),
        local_paths: local_paths.cloned(),
    };

    if !force_refresh
        && !ttl.is_zero()
        && let Some(cached) = antigravity_models_cache().get(&cache_key, ttl)
    {
        return cached;
    }

    let catalog = if let (Some(base_url), Some(csrf)) = (norm_base_url.as_deref(), norm_csrf) {
        let ls_models = probe_ls_models_rpc(base_url, csrf).await;
        if !ls_models.is_empty() {
            build_live_catalog(ls_models, "antigravity_ls")
        } else {
            discover_after_ls_fallback(local_paths).await
        }
    } else {
        discover_after_ls_fallback(local_paths).await
    };

    if !ttl.is_zero() {
        antigravity_models_cache().insert(cache_key, catalog.clone(), ttl);
    }
    catalog
}

async fn discover_after_ls_fallback(
    local_paths: Option<&LocalProjectDiscoveryPaths>,
) -> AntigravityModelCatalog {
    let cli_models = probe_agy_cli_models().await;
    if !cli_models.is_empty() {
        return build_live_catalog(cli_models, "agy_cli");
    }

    if let Some(paths) = local_paths {
        let local_models = probe_local_model_catalogs(paths).await;
        if !local_models.is_empty() {
            return build_live_catalog(local_models, "local_config");
        }
    }

    AntigravityModelCatalog::static_fallback()
}
