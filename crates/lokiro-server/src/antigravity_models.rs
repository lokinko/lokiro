//! Dynamic Antigravity model catalog discovery, TTL caching, fingerprinting, and change broadcast.
//!
//! Probes official Antigravity Language Server Connect endpoints with bounded TTL caching and
//! falls back identically to `lokiro_runtime::antigravity_model_presets()` when the Language
//! Server is unavailable or returns unimplemented (404/501).

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use lokiro_core::{ReasoningEffort, read_first_nonempty_json_str, sha256_hex};
use lokiro_runtime::{
    AntigravityModelPreset, AntigravityModelTier, DEFAULT_ANTIGRAVITY_EFFORT,
    DEFAULT_ANTIGRAVITY_MODEL, antigravity_default_effort_for_model, antigravity_model_presets,
    antigravity_tier_for_effort, find_antigravity_model_preset, local_http_client,
};

use crate::routes::{AntigravitySessionInfo, resolve_antigravity_session_info};
use crate::state::AppState;

/// Default in-memory TTL for Antigravity model catalog discovery (`LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS`).
pub const DEFAULT_ANTIGRAVITY_MODELS_CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_ANTIGRAVITY_MODELS_CACHE_ENTRIES: usize = 64;
const LS_MODELS_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Source tag used when models were discovered live from the local Antigravity Language Server.
pub const ANTIGRAVITY_MODELS_SOURCE_LS: &str = "antigravity_ls";
/// Source tag used when falling back to compiled-in `lokiro_runtime::antigravity_model_presets()`.
pub const ANTIGRAVITY_MODELS_SOURCE_STATIC_FALLBACK: &str = "static_fallback";

/// Official Antigravity Language Server Connect RPC endpoints probed in priority order.
pub const ANTIGRAVITY_LS_MODEL_ENDPOINTS: &[(&str, &str)] = &[
    ("product.v1.ConversationService", "ListModels"),
    ("product.v1.ModelService", "ListModels"),
    ("product.v1.ConversationService", "GetModels"),
    ("product.v1.ConversationService", "GetCascadeModelConfigData"),
    ("product.v1.ConversationService", "GetModelConfig"),
    ("product.v1.ConversationService", "GetUserStatus"),
];

/// Normalized Antigravity model entry returned by dynamic LS discovery or static fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredAntigravityModel {
    pub id: String,
    pub label: String,
    pub tier: AntigravityModelTier,
    pub default_effort: ReasoningEffort,
    pub description: String,
    pub is_abstract_tier: bool,
    pub map_to_tier_on_create: bool,
    pub maps_to: Option<String>,
    pub is_default: Option<bool>,
    pub deprecated: Option<bool>,
    pub source: String,
}

/// Complete resolved Antigravity model catalog snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityModelCatalog {
    pub available: bool,
    pub source: String,
    pub refreshed_at: DateTime<Utc>,
    pub fingerprint: String,
    pub default_model: String,
    pub default_effort: Option<ReasoningEffort>,
    pub models: Vec<DiscoveredAntigravityModel>,
}

#[derive(Debug, Clone)]
struct LiveLsModelsResult {
    endpoint: String,
    models: Vec<DiscoveredAntigravityModel>,
    default_model: String,
    default_effort: Option<ReasoningEffort>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ModelsCacheKey {
    ls_base_url: String,
    csrf_token: String,
}

type ModelsCacheMap = HashMap<ModelsCacheKey, (Instant, AntigravityModelCatalog)>;

fn antigravity_models_cache() -> &'static tokio::sync::RwLock<ModelsCacheMap> {
    static CACHE: OnceLock<tokio::sync::RwLock<ModelsCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::RwLock::new(HashMap::new()))
}

/// Returns the effective TTL for Antigravity model catalog caching, respecting optional
/// `LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS` override (`0` disables caching).
pub fn antigravity_models_cache_ttl() -> Duration {
    if let Ok(raw) = std::env::var("LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return Duration::from_secs(secs);
    }
    DEFAULT_ANTIGRAVITY_MODELS_CACHE_TTL
}

/// Clears cached Antigravity model catalogs (for a specific session or globally).
pub async fn invalidate_antigravity_models_cache(session: Option<&AntigravitySessionInfo>) {
    let mut guard = antigravity_models_cache().write().await;
    if let Some(s) = session {
        if let (Some(base_url), Some(csrf_token)) = (s.ls_base_url.as_ref(), s.csrf_token.as_ref()) {
            guard.remove(&ModelsCacheKey {
                ls_base_url: base_url.clone(),
                csrf_token: csrf_token.clone(),
            });
        }
    } else {
        guard.clear();
    }
}

/// Builds the static fallback catalog matching `lokiro_runtime::antigravity_model_presets()` identically.
pub fn static_antigravity_model_catalog() -> AntigravityModelCatalog {
    let models: Vec<DiscoveredAntigravityModel> = antigravity_model_presets()
        .iter()
        .map(discovered_model_from_static_preset)
        .collect();
    let default_model = DEFAULT_ANTIGRAVITY_MODEL.to_string();
    let default_effort = Some(DEFAULT_ANTIGRAVITY_EFFORT);
    let fingerprint = compute_catalog_fingerprint(
        false,
        ANTIGRAVITY_MODELS_SOURCE_STATIC_FALLBACK,
        &default_model,
        default_effort,
        &models,
    );
    AntigravityModelCatalog {
        available: false,
        source: ANTIGRAVITY_MODELS_SOURCE_STATIC_FALLBACK.to_string(),
        refreshed_at: Utc::now(),
        fingerprint,
        default_model,
        default_effort,
        models,
    }
}

/// Resolves the active Antigravity model catalog for `state` (with optional `force_refresh` cache bypass).
pub async fn resolve_antigravity_model_catalog(
    state: &AppState,
    force_refresh: bool,
) -> AntigravityModelCatalog {
    let session = resolve_antigravity_session_info(state).await;
    resolve_antigravity_model_catalog_for_session(&session, force_refresh).await
}

/// Resolves the active Antigravity model catalog for an already-resolved `AntigravitySessionInfo`.
pub(crate) async fn resolve_antigravity_model_catalog_for_session(
    session: &AntigravitySessionInfo,
    force_refresh: bool,
) -> AntigravityModelCatalog {
    let (Some(base_url), Some(csrf_token)) =
        (session.ls_base_url.as_deref(), session.csrf_token.as_deref())
    else {
        return static_antigravity_model_catalog();
    };

    let ttl = antigravity_models_cache_ttl();
    let cache_key = ModelsCacheKey {
        ls_base_url: base_url.to_string(),
        csrf_token: csrf_token.to_string(),
    };

    if !force_refresh && !ttl.is_zero() {
        let guard = antigravity_models_cache().read().await;
        if let Some((cached_at, catalog)) = guard.get(&cache_key)
            && cached_at.elapsed() < ttl
        {
            return catalog.clone();
        }
    }

    let catalog = match fetch_antigravity_models_from_ls(base_url, csrf_token).await {
        Some(live) => {
            tracing::debug!(
                endpoint = %live.endpoint,
                model_count = live.models.len(),
                default_model = %live.default_model,
                "discovered live Antigravity model catalog from Language Server"
            );
            let fingerprint = compute_catalog_fingerprint(
                true,
                ANTIGRAVITY_MODELS_SOURCE_LS,
                &live.default_model,
                live.default_effort,
                &live.models,
            );
            AntigravityModelCatalog {
                available: true,
                source: ANTIGRAVITY_MODELS_SOURCE_LS.to_string(),
                refreshed_at: Utc::now(),
                fingerprint,
                default_model: live.default_model,
                default_effort: live.default_effort,
                models: live.models,
            }
        }
        None => static_antigravity_model_catalog(),
    };

    if !ttl.is_zero() {
        let mut guard = antigravity_models_cache().write().await;
        if guard.len() >= MAX_ANTIGRAVITY_MODELS_CACHE_ENTRIES {
            guard.retain(|_, (ts, _)| ts.elapsed() < ttl);
            if guard.len() >= MAX_ANTIGRAVITY_MODELS_CACHE_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(cache_key, (Instant::now(), catalog.clone()));
    }

    catalog
}

/// Records the latest observed live catalog fingerprint on `AppState` and emits
/// `connectors.models_refreshed` audit events to active workspaces when the live fingerprint
/// changes relative to the previous observed fingerprint.
///
/// Returns `true` if a live fingerprint change was detected and emitted.
pub async fn observe_antigravity_models_catalog(
    state: &AppState,
    catalog: &AntigravityModelCatalog,
) -> bool {
    if !catalog.available {
        return false;
    }

    {
        let guard = state.antigravity_models_fingerprint.read().await;
        if guard.as_deref() == Some(catalog.fingerprint.as_str()) {
            return false;
        }
    }

    let changed = {
        let mut guard = state.antigravity_models_fingerprint.write().await;
        match guard.as_deref() {
            Some(prev) if prev == catalog.fingerprint => false,
            Some(_) => {
                *guard = Some(catalog.fingerprint.clone());
                true
            }
            None => {
                *guard = Some(catalog.fingerprint.clone());
                false
            }
        }
    };

    if changed {
        emit_antigravity_models_refreshed(state, catalog).await;
    }

    changed
}

/// Probes the local Antigravity Language Server (bypassing TTL cache) when an LS session is
/// configured, updates `AppState::antigravity_models_fingerprint`, and emits
/// `connectors.models_refreshed` audit events when the live catalog fingerprint changes.
///
/// Returns `true` if a live catalog change was detected and broadcast.
pub async fn poll_antigravity_models_and_notify(state: &AppState) -> bool {
    let session = resolve_antigravity_session_info(state).await;
    if session.ls_base_url.is_none() || session.csrf_token.is_none() {
        return false;
    }
    let catalog = resolve_antigravity_model_catalog_for_session(&session, true).await;
    observe_antigravity_models_catalog(state, &catalog).await
}

async fn emit_antigravity_models_refreshed(state: &AppState, catalog: &AntigravityModelCatalog) {
    let Ok(workspaces) = state.store.list_workspaces().await else {
        return;
    };
    let payload = json!({
        "provider": "antigravity",
        "source": catalog.source,
        "fingerprint": catalog.fingerprint,
        "default_model": catalog.default_model,
        "model_count": catalog.models.len(),
        "refreshed_at": catalog.refreshed_at.to_rfc3339(),
    });
    for ws in workspaces {
        if let Err(err) = state
            .store
            .append_audit_event(
                &ws.id,
                None,
                None,
                None,
                "connectors.models_refreshed",
                "system",
                payload.clone(),
            )
            .await
        {
            tracing::debug!(
                workspace_id = %ws.id,
                error = %err,
                "failed to emit connectors.models_refreshed audit event"
            );
        }
    }
}

/// Fetches live Antigravity model definitions from the local Language Server.
///
/// Isolated behind a single function so parent roll-up can delegate directly to
/// `lokiro_runtime::discover_antigravity_models`.
async fn fetch_antigravity_models_from_ls(
    base_url: &str,
    csrf_token: &str,
) -> Option<LiveLsModelsResult> {
    for &(service, method) in ANTIGRAVITY_LS_MODEL_ENDPOINTS {
        match call_ls_models_connect(base_url, csrf_token, service, method).await {
            Ok(val) => {
                if let Some((models, default_model, default_effort)) = parse_ls_models_payload(&val)
                {
                    return Some(LiveLsModelsResult {
                        endpoint: format!("{service}/{method}"),
                        models,
                        default_model,
                        default_effort,
                    });
                }
            }
            Err((Some(status), body))
                if lokiro_runtime::antigravity::is_connect_unimplemented_error(status, &body) =>
            {
                continue;
            }
            Err((Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN), _)) => {
                break;
            }
            Err((None, _)) => {
                // Connection refused / timeout: LS is unreachable, stop probing further endpoints.
                break;
            }
            Err(_) => {
                continue;
            }
        }
    }
    None
}

async fn call_ls_models_connect(
    base_url: &str,
    csrf_token: &str,
    service: &str,
    method: &str,
) -> Result<Value, (Option<StatusCode>, String)> {
    let url = format!("{base_url}/{service}/{method}");
    let resp = local_http_client()
        .post(&url)
        .timeout(LS_MODELS_REQUEST_TIMEOUT)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", csrf_token)
        .json(&json!({}))
        .send()
        .await
        .map_err(|err| (None, err.to_string()))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err((Some(status), text));
    }
    serde_json::from_str::<Value>(&text).map_err(|err| (Some(status), err.to_string()))
}

// =============================================================================
// Catalog Construction, Parsing & Fingerprinting Helpers
// =============================================================================

pub(crate) fn compute_catalog_fingerprint(
    available: bool,
    source: &str,
    default_model: &str,
    default_effort: Option<ReasoningEffort>,
    models: &[DiscoveredAntigravityModel],
) -> String {
    let items: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "label": m.label,
                "tier": m.tier.as_str(),
                "default_effort": m.default_effort.as_str(),
                "is_default": m.is_default,
                "deprecated": m.deprecated,
            })
        })
        .collect();
    let canonical = json!({
        "available": available,
        "source": source,
        "default_model": default_model,
        "default_effort": default_effort.as_ref().map(ReasoningEffort::as_str),
        "models": items,
    })
    .to_string();
    format!("sha256:{}", sha256_hex(canonical.as_bytes()))
}

fn format_static_preset_mapping_and_description(
    preset: &AntigravityModelPreset,
) -> (Option<String>, String) {
    let tier_str = preset.tier.as_str();
    if preset.is_abstract_tier {
        let target_text = match tier_str {
            "pro" => "gemini-4-hydrogen-tiered-xhigh (server pro tier)",
            "flash" => "gemini-4-hydrogen-tiered-high (server flash tier)",
            "flash_lite" => "gemini-3.5-flash-lite (Gemini 3.5 Flash Lite)",
            _ => tier_str,
        };
        (
            Some(target_text.to_string()),
            format!(
                "{} (default effort: {}); server-managed '{}' tier routes to {target_text}",
                preset.display_name,
                preset.default_effort.as_str(),
                tier_str
            ),
        )
    } else if preset.map_to_tier_on_create {
        (
            Some(format!("{tier_str} (Conversation) / {} (CLI)", preset.id)),
            format!(
                "{} (default effort: {}); ConversationService maps to '{}' tier and CLI uses '{}'",
                preset.display_name,
                preset.default_effort.as_str(),
                tier_str,
                preset.id
            ),
        )
    } else {
        let fallback_chain = if tier_str == "pro" && preset.id != "gemini-4-neon-high" {
            "gemini-4-neon-high -> pro".to_string()
        } else {
            tier_str.to_string()
        };
        (
            Some(format!("{} (fallback -> {fallback_chain})", preset.id)),
            format!(
                "{} (default effort: {}); sends concrete model ID '{}' directly and falls back to {fallback_chain} only if rejected",
                preset.display_name,
                preset.default_effort.as_str(),
                preset.id
            ),
        )
    }
}

fn discovered_model_from_static_preset(preset: &AntigravityModelPreset) -> DiscoveredAntigravityModel {
    let (maps_to, description) = format_static_preset_mapping_and_description(preset);
    DiscoveredAntigravityModel {
        id: preset.id.to_string(),
        label: preset.display_name.to_string(),
        tier: preset.tier,
        default_effort: preset.default_effort,
        description,
        is_abstract_tier: preset.is_abstract_tier,
        map_to_tier_on_create: preset.map_to_tier_on_create,
        maps_to,
        is_default: (preset.id == DEFAULT_ANTIGRAVITY_MODEL).then_some(true),
        deprecated: None,
        source: ANTIGRAVITY_MODELS_SOURCE_STATIC_FALLBACK.to_string(),
    }
}

#[derive(Debug, Clone)]
struct ParsedRawModel {
    model: DiscoveredAntigravityModel,
    explicit_default: bool,
    recommended: bool,
}

fn parse_ls_models_payload(
    payload: &Value,
) -> Option<(Vec<DiscoveredAntigravityModel>, String, Option<ReasoningEffort>)> {
    let mut default_hint: Option<String> = None;
    let mut raw_items: Vec<ParsedRawModel> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    collect_models_from_container(payload, 0, &mut default_hint, &mut raw_items, &mut seen_ids);
    if raw_items.is_empty() {
        return None;
    }

    let chosen_default_id = select_default_model_id(&raw_items, default_hint.as_deref());
    let mut chosen_effort: Option<ReasoningEffort> = None;
    let mut models: Vec<DiscoveredAntigravityModel> = Vec::with_capacity(raw_items.len());
    for mut item in raw_items {
        let is_def = item.model.id == chosen_default_id;
        item.model.is_default = is_def.then_some(true);
        if is_def {
            chosen_effort = Some(item.model.default_effort);
        }
        models.push(item.model);
    }

    Some((
        models,
        chosen_default_id,
        chosen_effort.or(Some(DEFAULT_ANTIGRAVITY_EFFORT)),
    ))
}

fn select_default_model_id(items: &[ParsedRawModel], default_hint: Option<&str>) -> String {
    if let Some(hint) = default_hint {
        let hint_norm = normalize_discovered_model_id(hint);
        if let Some(found) = items
            .iter()
            .find(|item| item.model.id.eq_ignore_ascii_case(&hint_norm))
        {
            return found.model.id.clone();
        }
    }
    if let Some(found) = items.iter().find(|item| item.explicit_default) {
        return found.model.id.clone();
    }
    if let Some(found) = items.iter().find(|item| item.recommended) {
        return found.model.id.clone();
    }
    if let Some(found) = items
        .iter()
        .find(|item| item.model.id == DEFAULT_ANTIGRAVITY_MODEL)
    {
        return found.model.id.clone();
    }
    if let Some(found) = items.iter().find(|item| item.model.deprecated != Some(true)) {
        return found.model.id.clone();
    }
    items
        .first()
        .map(|item| item.model.id.clone())
        .unwrap_or_else(|| DEFAULT_ANTIGRAVITY_MODEL.to_string())
}

fn collect_models_from_container(
    val: &Value,
    depth: usize,
    default_hint: &mut Option<String>,
    out: &mut Vec<ParsedRawModel>,
    seen_ids: &mut HashSet<String>,
) {
    if depth > 6 {
        return;
    }

    if let Some(arr) = val.as_array() {
        for item in arr {
            push_parsed_model(item, out, seen_ids);
        }
        return;
    }

    let Some(map) = val.as_object() else {
        return;
    };

    if default_hint.is_none() {
        *default_hint = extract_container_default_hint(val);
    }

    for array_key in [
        "models",
        "clientModelConfigs",
        "client_model_configs",
        "modelConfigs",
        "model_configs",
        "availableModels",
        "available_models",
        "supportedModels",
        "supported_models",
        "items",
        "data",
    ] {
        if let Some(arr) = map.get(array_key).and_then(Value::as_array) {
            for item in arr {
                push_parsed_model(item, out, seen_ids);
            }
            if !out.is_empty() {
                return;
            }
        }
    }

    for nested_key in [
        "cascadeModelConfigData",
        "cascade_model_config_data",
        "modelConfigData",
        "model_config_data",
        "modelConfig",
        "model_config",
        "userStatus",
        "user_status",
        "planStatus",
        "plan_status",
        "config",
        "result",
        "data",
        "response",
    ] {
        if let Some(child) = map.get(nested_key)
            && child.is_object()
        {
            collect_models_from_container(child, depth + 1, default_hint, out, seen_ids);
            if !out.is_empty() {
                return;
            }
        }
    }
}

fn extract_container_default_hint(val: &Value) -> Option<String> {
    if let Some(s) = read_first_nonempty_json_str(
        val,
        &[
            "defaultModel",
            "default_model",
            "defaultModelId",
            "default_model_id",
            "recommendedModel",
            "recommended_model",
        ],
    ) {
        return Some(s);
    }
    let map = val.as_object()?;
    for key in [
        "defaultOverrideModelConfig",
        "default_override_model_config",
        "defaultModelConfig",
        "default_model_config",
    ] {
        if let Some(child) = map.get(key) {
            if let Some(s) = child.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
            if let Some(id) = extract_raw_model_id_from_object(child) {
                return Some(id);
            }
        }
    }
    None
}

fn push_parsed_model(
    item: &Value,
    out: &mut Vec<ParsedRawModel>,
    seen_ids: &mut HashSet<String>,
) {
    let Some(parsed) = parse_model_entry(item) else {
        return;
    };
    let dedup_key = parsed.model.id.to_ascii_lowercase();
    if seen_ids.insert(dedup_key) {
        out.push(parsed);
    } else if let Some(existing) = out
        .iter_mut()
        .find(|m| m.model.id.eq_ignore_ascii_case(&parsed.model.id))
    {
        if parsed.explicit_default {
            existing.explicit_default = true;
        }
        if parsed.recommended {
            existing.recommended = true;
        }
    }
}

fn json_bool(val: &Value, keys: &[&str]) -> Option<bool> {
    let map = val.as_object()?;
    for key in keys {
        if let Some(b) = map.get(*key).and_then(Value::as_bool) {
            return Some(b);
        }
    }
    None
}

fn extract_raw_model_id_from_object(val: &Value) -> Option<String> {
    if let Some(id) = read_first_nonempty_json_str(
        val,
        &["id", "modelId", "model_id", "modelName", "model_name", "slug"],
    ) {
        return Some(id);
    }
    if let Some(model_str) = val
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(model_str.to_string());
    }
    if let Some(moa) = val
        .get("modelOrAlias")
        .or_else(|| val.get("model_or_alias"))
        .and_then(Value::as_object)
    {
        let alias = moa
            .get("alias")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let model = moa
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(a) = alias
            && !a.to_ascii_uppercase().starts_with("MODEL_ALIAS_")
        {
            return Some(a.to_string());
        }
        if let Some(m) = model {
            return Some(m.to_string());
        }
        if let Some(a) = alias {
            return Some(a.to_string());
        }
    }
    if let Some(name) = val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(name.to_string());
    }
    None
}

fn strip_known_model_prefix(raw: &str) -> &str {
    let lower = raw.to_ascii_lowercase();
    for prefix in ["models/", "antigravity/", "antigravity:"] {
        if lower.starts_with(prefix) {
            return &raw[prefix.len()..];
        }
    }
    raw
}

fn normalize_discovered_model_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = strip_known_model_prefix(trimmed).trim();
    let upper = stripped.to_ascii_uppercase();
    if (upper.starts_with("MODEL_PLACEHOLDER_") || upper.starts_with("MODEL_ALIAS_"))
        && let Some(preset) = find_antigravity_model_preset(stripped)
    {
        return preset.id.to_string();
    }
    stripped.to_string()
}

fn parse_reasoning_effort(raw: &str) -> Option<ReasoningEffort> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" => Some(ReasoningEffort::Minimal),
        "low" => Some(ReasoningEffort::Low),
        "medium" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" | "x_high" | "x-high" => Some(ReasoningEffort::XHigh),
        "max" => Some(ReasoningEffort::Max),
        _ => None,
    }
}

fn has_segment(lower: &str, token: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|seg| seg == token)
}

fn infer_tier_for_live_model(id: &str, label: &str, effort: Option<ReasoningEffort>) -> AntigravityModelTier {
    let combined = format!("{} {}", id.to_ascii_lowercase(), label.to_ascii_lowercase());
    if combined.contains("flash-lite")
        || combined.contains("flash_lite")
        || combined.contains("flashlite")
        || (has_segment(&combined, "flash") && has_segment(&combined, "lite"))
    {
        return AntigravityModelTier::FlashLite;
    }
    if ["orchestrator", "neon", "hydrogen", "carbon", "argon", "sonnet", "opus", "pro", "ultra"]
        .iter()
        .any(|k| has_segment(&combined, k))
    {
        return AntigravityModelTier::Pro;
    }
    if combined.contains("flash") || has_segment(&combined, "haiku") || has_segment(&combined, "mini") {
        return AntigravityModelTier::Flash;
    }
    antigravity_tier_for_effort(effort)
}

fn parse_model_entry(item: &Value) -> Option<ParsedRawModel> {
    if let Some(raw_str) = item.as_str() {
        let id = normalize_discovered_model_id(raw_str);
        if id.is_empty() {
            return None;
        }
        return Some(build_parsed_live_model(
            id,
            None,
            None,
            None,
            None,
            None,
            false,
            false,
            None,
        ));
    }

    if !item.is_object() {
        return None;
    }

    if json_bool(item, &["disabled", "isDisabled", "is_disabled", "hidden", "isHidden", "is_hidden"])
        == Some(true)
    {
        return None;
    }
    if json_bool(item, &["visible", "isVisible", "is_visible", "supported", "isSupported", "is_supported", "enabled"])
        == Some(false)
    {
        return None;
    }

    let raw_id = extract_raw_model_id_from_object(item)?;
    let id = normalize_discovered_model_id(&raw_id);
    if id.is_empty() {
        return None;
    }

    let label = read_first_nonempty_json_str(
        item,
        &["displayName", "display_name", "label", "title"],
    )
    .or_else(|| {
        read_first_nonempty_json_str(item, &["name"])
            .filter(|n| !n.eq_ignore_ascii_case(&raw_id) && !n.eq_ignore_ascii_case(&id))
    });
    let description = read_first_nonempty_json_str(
        item,
        &["description", "detail", "subtitle", "summary", "note"],
    );
    let explicit_tier = read_first_nonempty_json_str(item, &["tier", "mappedTier", "mapped_tier"])
        .and_then(|s| AntigravityModelTier::from_str(&s).ok());
    let explicit_effort = read_first_nonempty_json_str(
        item,
        &["defaultEffort", "default_effort", "effort", "reasoningEffort", "reasoning_effort"],
    )
    .and_then(|s| parse_reasoning_effort(&s));
    let explicit_maps_to = read_first_nonempty_json_str(
        item,
        &["mapsTo", "maps_to", "targetModel", "target_model", "resolvedModel", "resolved_model"],
    );
    let explicit_default =
        json_bool(item, &["isDefault", "is_default", "default"]).unwrap_or(false);
    let recommended =
        json_bool(item, &["isRecommended", "is_recommended", "recommended"]).unwrap_or(false);
    let deprecated = json_bool(item, &["deprecated", "isDeprecated", "is_deprecated"])
        .and_then(|b| b.then_some(true));

    Some(build_parsed_live_model(
        id,
        label,
        description,
        explicit_tier,
        explicit_effort,
        explicit_maps_to,
        explicit_default,
        recommended,
        deprecated,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_parsed_live_model(
    id: String,
    explicit_label: Option<String>,
    explicit_description: Option<String>,
    explicit_tier: Option<AntigravityModelTier>,
    explicit_effort: Option<ReasoningEffort>,
    explicit_maps_to: Option<String>,
    explicit_default: bool,
    recommended: bool,
    deprecated: Option<bool>,
) -> ParsedRawModel {
    let static_match = find_antigravity_model_preset(&id);
    let label = explicit_label
        .or_else(|| static_match.map(|p| p.display_name.to_string()))
        .unwrap_or_else(|| id.clone());
    let default_effort = explicit_effort
        .or_else(|| static_match.map(|p| p.default_effort))
        .unwrap_or_else(|| antigravity_default_effort_for_model(Some(&id)));
    let tier = explicit_tier
        .or_else(|| static_match.map(|p| p.tier))
        .unwrap_or_else(|| infer_tier_for_live_model(&id, &label, Some(default_effort)));
    let is_abstract_tier = static_match
        .map(|p| p.is_abstract_tier)
        .unwrap_or_else(|| matches!(id.to_ascii_lowercase().as_str(), "pro" | "flash" | "flash_lite"));
    let map_to_tier_on_create = static_match
        .map(|p| p.map_to_tier_on_create)
        .unwrap_or(is_abstract_tier);

    let (default_maps_to, default_description) = if let Some(preset) = static_match {
        format_static_preset_mapping_and_description(preset)
    } else if is_abstract_tier {
        let tier_str = tier.as_str();
        (
            Some(tier_str.to_string()),
            format!(
                "{label} (default effort: {}); server-managed '{tier_str}' tier from Antigravity Language Server",
                default_effort.as_str()
            ),
        )
    } else {
        (
            Some(format!("{id} (fallback -> {})", tier.as_str())),
            format!(
                "{label} (default effort: {}); live model from Antigravity Language Server (tier: {})",
                default_effort.as_str(),
                tier.as_str()
            ),
        )
    };

    ParsedRawModel {
        model: DiscoveredAntigravityModel {
            id,
            label,
            tier,
            default_effort,
            description: explicit_description.unwrap_or(default_description),
            is_abstract_tier,
            map_to_tier_on_create,
            maps_to: explicit_maps_to.or(default_maps_to),
            is_default: None,
            deprecated,
            source: ANTIGRAVITY_MODELS_SOURCE_LS.to_string(),
        },
        explicit_default,
        recommended,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_list_models_payload_supports_defaults_deprecations_and_filters_hidden() {
        let payload = json!({
            "defaultModel": "gemini-5-nova-xhigh",
            "models": [
                {
                    "id": "models/gemini-5-nova-high",
                    "displayName": "Gemini 5 Nova (High)",
                    "description": "Next-gen flagship model"
                },
                {
                    "id": "gemini-5-nova-xhigh",
                    "displayName": "Gemini 5 Nova (XHigh)",
                    "defaultEffort": "xhigh",
                    "tier": "pro"
                },
                {
                    "id": "gemini-3-legacy",
                    "displayName": "Gemini 3 Legacy",
                    "deprecated": true
                },
                {
                    "id": "internal-hidden-model",
                    "displayName": "Internal Hidden",
                    "hidden": true
                },
                {
                    "id": "disabled-model",
                    "displayName": "Disabled",
                    "disabled": true
                }
            ]
        });

        let (models, default_model, default_effort) =
            parse_ls_models_payload(&payload).expect("expected parsed models");
        assert_eq!(default_model, "gemini-5-nova-xhigh");
        assert_eq!(default_effort, Some(ReasoningEffort::XHigh));
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "gemini-5-nova-high");
        assert_eq!(models[0].is_default, None);
        assert_eq!(models[0].description, "Next-gen flagship model");
        assert_eq!(models[1].id, "gemini-5-nova-xhigh");
        assert_eq!(models[1].is_default, Some(true));
        assert_eq!(models[1].tier, AntigravityModelTier::Pro);
        assert_eq!(models[2].id, "gemini-3-legacy");
        assert_eq!(models[2].deprecated, Some(true));
    }

    #[test]
    fn parse_user_status_nested_cascade_model_configs_normalizes_placeholders() {
        let payload = json!({
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {
                            "label": "Gemini 4 Neon (High)",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M532" },
                            "isRecommended": true
                        },
                        {
                            "label": "Gemini 5 Flash",
                            "modelOrAlias": { "alias": "gemini-5-flash" }
                        }
                    ],
                    "defaultOverrideModelConfig": {
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M532" }
                    }
                }
            }
        });

        let (models, default_model, default_effort) =
            parse_ls_models_payload(&payload).expect("expected nested cascade models");
        assert_eq!(default_model, "gemini-4-neon-high");
        assert_eq!(default_effort, Some(ReasoningEffort::High));
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-neon-high");
        assert_eq!(models[0].is_default, Some(true));
        assert_eq!(models[1].id, "gemini-5-flash");
        assert_eq!(models[1].tier, AntigravityModelTier::Flash);
    }

    #[test]
    fn fingerprint_is_deterministic_and_changes_on_catalog_mutation() {
        let cat_a = static_antigravity_model_catalog();
        let cat_b = static_antigravity_model_catalog();
        assert_eq!(cat_a.fingerprint, cat_b.fingerprint);

        let mut modified_models = cat_a.models.clone();
        modified_models[0].label = "Renamed Model".to_string();
        let fp_changed = compute_catalog_fingerprint(
            cat_a.available,
            &cat_a.source,
            &cat_a.default_model,
            cat_a.default_effort,
            &modified_models,
        );
        assert_ne!(cat_a.fingerprint, fp_changed);
    }
}
