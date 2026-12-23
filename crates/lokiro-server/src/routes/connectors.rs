use super::*;

// =============================================================================
// Agents & Leases
// =============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct OptionalWorkspaceQuery { workspace_id: Option<String> }

pub(super) async fn list_workspace_agents(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<AgentInfo>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_agents(&id).await?))
}

async fn collect_across_workspaces<T, F, Fut>(state: &AppState, ws_opt: Option<String>, fetch: F) -> ApiResult<Json<Vec<T>>>
where
    F: Fn(String) -> Fut, Fut: std::future::Future<Output = lokiro_core::LokiroResult<Vec<T>>>,
{
    if let Some(ws_id) = ws_opt { return Ok(Json(fetch(ws_id).await?)); }
    let mut out = Vec::new();
    for ws in state.store.list_workspaces().await? { out.extend(fetch(ws.id).await?); }
    Ok(Json(out))
}

pub(super) async fn list_all_agents(State(state): State<AppState>, Query(q): Query<OptionalWorkspaceQuery>) -> ApiResult<Json<Vec<AgentInfo>>> {
    collect_across_workspaces(&state, q.workspace_id, |ws_id| { let s = state.store.clone(); async move { s.list_agents(&ws_id).await } }).await
}

pub(super) async fn list_workspace_leases(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<FileLease>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_active_leases(&id).await?))
}

pub(super) async fn list_all_leases(State(state): State<AppState>, Query(q): Query<OptionalWorkspaceQuery>) -> ApiResult<Json<Vec<FileLease>>> {
    collect_across_workspaces(&state, q.workspace_id, |ws_id| { let s = state.store.clone(); async move { s.list_active_leases(&ws_id).await } }).await
}

pub(super) async fn release_lease(State(state): State<AppState>, AxumPath(lease_id): AxumPath<String>) -> ApiResult<StatusCode> {
    state.store.release_lease(&lease_id, "human_director").await?;
    let _ = state.lease_mgr.release_by_id(&lease_id);
    Ok(StatusCode::NO_CONTENT)
}

// =============================================================================
// Connectors
// =============================================================================

#[derive(Debug, Serialize)]
pub(super) struct RuntimeToolHealth { name: &'static str, available: bool, version: Option<String>, path: Option<String>, detail: Option<String> }

/// Structured model preset option serialized on [`ProviderModelPreset::model_options`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModelOption {
    pub id: String,
    pub label: String,
    pub mapped_tier: Option<String>,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maps_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deprecated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModelPreset {
    pub provider: AgentProvider,
    pub label: String,
    pub default_transport: AgentTransport,
    pub supported_transports: Vec<AgentTransport>,
    pub models: Vec<String>,
    pub model_options: Vec<ProviderModelOption>,
    pub efforts: Vec<ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_tier_map: Option<BTreeMap<String, String>>,
    pub default_model: String,
    pub default_effort: Option<ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_refreshed_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_fingerprint: Option<String>,
}

/// Response returned by `GET /api/v1/antigravity/models`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntigravityModelsResponse {
    pub available: bool,
    pub source: String,
    pub refreshed_at: DateTime<Utc>,
    pub fingerprint: String,
    pub default_model: String,
    pub default_effort: Option<ReasoningEffort>,
    pub models: Vec<String>,
    pub model_options: Vec<ProviderModelOption>,
    pub efforts: Vec<ReasoningEffort>,
    pub effort_tier_map: BTreeMap<String, String>,
    pub preset: ProviderModelPreset,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RefreshQuery {
    refresh: Option<bool>,
}

#[derive(Debug, Serialize)]
pub(super) struct ConnectorsStatusResponse {
    mcp_http_url: String, antigravity_config_path: Option<String>, antigravity_configured: bool, antigravity_config_json: String, codex_mcp_add_command: String,
    runtimes: Vec<RuntimeToolHealth>, env_keys: HashMap<String, bool>, profiles: Vec<ConnectorProfile>, provider_presets: Vec<ProviderModelPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")] antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] host_antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] host_workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] project_binding_status: Option<WorkspaceProjectBindingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")] project_binding_warning: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct WorkspaceConnectorsStatusQuery { refresh: Option<bool> }

#[derive(Debug, Deserialize)]
pub(super) struct ConnectorsStatusQuery { workspace_id: Option<String>, workspace_path: Option<String>, refresh: Option<bool> }

pub(super) async fn get_antigravity_models(
    State(state): State<AppState>,
    Query(q): Query<RefreshQuery>,
) -> ApiResult<Json<AntigravityModelsResponse>> {
    let refresh = q.refresh.unwrap_or(false);
    let session = resolve_antigravity_session_info(&state).await;
    let catalog =
        crate::antigravity_models::resolve_antigravity_model_catalog_for_session(&session, refresh)
            .await;
    crate::antigravity_models::observe_antigravity_models_catalog(&state, &catalog).await;
    Ok(Json(build_antigravity_models_response(&catalog)))
}

pub(super) async fn get_workspace_connectors_status(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<WorkspaceConnectorsStatusQuery>,
) -> ApiResult<Json<ConnectorsStatusResponse>> {
    let refresh = q.refresh.unwrap_or(false);
    let session = resolve_antigravity_session_info(&state).await;
    let (ws, profiles, (_ls_available, projects), agy_catalog) = tokio::try_join!(
        async { state.store.get_workspace(&id).await.map_err(ApiError::from) },
        async { state.store.list_connector_profiles(&id).await.map_err(ApiError::from) },
        async { Ok::<_, ApiError>(discover_antigravity_projects_from_ls_with_options(&session, refresh).await) },
        async { Ok::<_, ApiError>(crate::antigravity_models::resolve_antigravity_model_catalog_for_session(&session, refresh).await) },
    )?;
    crate::antigravity_models::observe_antigravity_models_catalog(&state, &agy_catalog).await;
    let binding = evaluate_workspace_antigravity_binding(&ws, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
    Ok(Json(build_connectors_status(Path::new(&binding.normalized_root_path), state.http_port, profiles, Some(&binding), &session, &agy_catalog, refresh).await))
}

pub(super) async fn get_global_connectors_status(State(state): State<AppState>, Query(q): Query<ConnectorsStatusQuery>) -> ApiResult<Json<ConnectorsStatusResponse>> {
    let refresh = q.refresh.unwrap_or(false);
    let session = resolve_antigravity_session_info(&state).await;
    let (root, profiles, ws_opt) = if let Some(ws_id) = q.workspace_id {
        let (ws, profs) = tokio::try_join!(
            state.store.get_workspace(&ws_id),
            state.store.list_connector_profiles(&ws_id),
        )?;
        (PathBuf::from(resolve_local_workspace_root_path(&ws.root_path)), profs, Some(ws))
    } else if let Some(path) = q.workspace_path {
        (PathBuf::from(resolve_local_workspace_root_path(&path)), Vec::new(), None)
    } else if let Some(first) = state.store.list_workspaces().await?.into_iter().next() {
        let profs = state.store.list_connector_profiles(&first.id).await?;
        (PathBuf::from(resolve_local_workspace_root_path(&first.root_path)), profs, Some(first))
    } else { (std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")), Vec::new(), None) };
    let (binding, agy_catalog) = tokio::join!(
        async {
            if let Some(ref ws) = ws_opt {
                let (_ls_available, projects) = discover_antigravity_projects_from_ls_with_options(&session, refresh).await;
                Some(evaluate_workspace_antigravity_binding(ws, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref()))
            } else {
                None
            }
        },
        crate::antigravity_models::resolve_antigravity_model_catalog_for_session(&session, refresh),
    );
    crate::antigravity_models::observe_antigravity_models_catalog(&state, &agy_catalog).await;
    Ok(Json(build_connectors_status(&root, state.http_port, profiles, binding.as_ref(), &session, &agy_catalog, refresh).await))
}

fn antigravity_effort_tier_map() -> BTreeMap<String, String> {
    ANTIGRAVITY_SUPPORTED_EFFORTS
        .iter()
        .map(|effort| {
            (
                effort.as_str().to_string(),
                antigravity_tier_for_effort(Some(*effort)).as_str().to_string(),
            )
        })
        .collect()
}

/// Converts a discovered or static fallback [`crate::antigravity_models::DiscoveredAntigravityModel`]
/// into a [`ProviderModelOption`].
pub(super) fn build_antigravity_model_option(
    model: &crate::antigravity_models::DiscoveredAntigravityModel,
) -> ProviderModelOption {
    let tier_str = model.tier.as_str().to_string();
    let kind = if model.is_abstract_tier { "tier" } else { "model" }.to_string();
    ProviderModelOption {
        id: model.id.clone(),
        label: model.label.clone(),
        mapped_tier: Some(tier_str.clone()),
        description: model.description.clone(),
        tier: Some(tier_str),
        kind: Some(kind),
        maps_to: model.maps_to.clone(),
        default_effort: Some(model.default_effort),
        is_default: model.is_default,
        deprecated: model.deprecated,
        source: Some(model.source.clone()),
    }
}

/// Builds a [`ProviderModelPreset`] for Antigravity from a resolved [`crate::antigravity_models::AntigravityModelCatalog`].
pub(super) fn build_antigravity_preset_from_catalog(
    catalog: &crate::antigravity_models::AntigravityModelCatalog,
) -> ProviderModelPreset {
    let model_options: Vec<ProviderModelOption> =
        catalog.models.iter().map(build_antigravity_model_option).collect();
    let models: Vec<String> = model_options.iter().map(|opt| opt.id.clone()).collect();
    ProviderModelPreset {
        provider: AgentProvider::Antigravity,
        label: "Antigravity (Subscription / CLI)".to_string(),
        default_transport: AgentTransport::AntigravityConversation,
        supported_transports: vec![
            AgentTransport::AntigravityConversation,
            AgentTransport::McpStreamableHttp,
            AgentTransport::McpStdio,
            AgentTransport::AntigravityCli,
        ],
        models,
        model_options,
        efforts: ANTIGRAVITY_SUPPORTED_EFFORTS.to_vec(),
        effort_tier_map: Some(antigravity_effort_tier_map()),
        default_model: catalog.default_model.clone(),
        default_effort: catalog.default_effort,
        models_source: Some(catalog.source.clone()),
        models_refreshed_at: Some(catalog.refreshed_at),
        models_fingerprint: Some(catalog.fingerprint.clone()),
    }
}

/// Builds the dedicated [`AntigravityModelsResponse`] JSON payload from a resolved catalog.
pub(super) fn build_antigravity_models_response(
    catalog: &crate::antigravity_models::AntigravityModelCatalog,
) -> AntigravityModelsResponse {
    let effort_tier_map = antigravity_effort_tier_map();
    let preset = build_antigravity_preset_from_catalog(catalog);
    AntigravityModelsResponse {
        available: catalog.available,
        source: catalog.source.clone(),
        refreshed_at: catalog.refreshed_at,
        fingerprint: catalog.fingerprint.clone(),
        default_model: catalog.default_model.clone(),
        default_effort: catalog.default_effort,
        models: preset.models.clone(),
        model_options: preset.model_options.clone(),
        efforts: preset.efforts.clone(),
        effort_tier_map,
        preset,
    }
}

/// Builds a [`ProviderModelOption`] for non-Antigravity provider presets.
pub(super) fn static_model_option(
    id: &str, label: &str, mapped_tier: Option<&str>, description: &str, default_effort: Option<ReasoningEffort>,
) -> ProviderModelOption {
    ProviderModelOption {
        id: id.to_string(),
        label: label.to_string(),
        mapped_tier: mapped_tier.map(ToString::to_string),
        description: description.to_string(),
        tier: mapped_tier.map(ToString::to_string),
        kind: Some("model".to_string()),
        maps_to: None,
        default_effort,
        is_default: None,
        deprecated: None,
        source: None,
    }
}

impl ProviderModelPreset {
    fn with_models_from_options(mut self) -> Self {
        self.models = self.model_options.iter().map(|opt| opt.id.clone()).collect();
        self
    }
}

#[allow(dead_code)]
pub(super) fn default_provider_presets() -> Vec<ProviderModelPreset> {
    let static_catalog = crate::antigravity_models::static_antigravity_model_catalog();
    provider_presets_with_antigravity_catalog(&static_catalog)
}

pub(super) fn provider_presets_with_antigravity_catalog(
    agy_catalog: &crate::antigravity_models::AntigravityModelCatalog,
) -> Vec<ProviderModelPreset> {
    vec![
        build_antigravity_preset_from_catalog(agy_catalog),
        ProviderModelPreset {
            provider: AgentProvider::Codex, label: "Codex (Subscription CLI / App-Server / API)".to_string(), default_transport: AgentTransport::McpStreamableHttp,
            supported_transports: vec![AgentTransport::McpStreamableHttp, AgentTransport::McpStdio, AgentTransport::CodexAppServer, AgentTransport::CodexExec, AgentTransport::CodexApi], models: Vec::new(),
            model_options: vec![
                static_model_option("codex/gpt-6.2-sol", "Codex GPT-6.2 Sol", None, "Default Codex flagship coding model", Some(ReasoningEffort::High)),
                static_model_option("gpt-6.1-sol", "GPT-6.1 Sol", None, "Previous Codex 6.1 Sol model", Some(ReasoningEffort::High)),
                static_model_option("gpt-5-codex", "GPT-5 Codex", None, "GPT-5 Codex software engineering model", Some(ReasoningEffort::High)), static_model_option("o3", "OpenAI o3", None, "Deep reasoning OpenAI o3 model", Some(ReasoningEffort::High)),
                static_model_option(DEFAULT_CODEX_API_MODEL, "GPT-4.1 (Codex API Default)", None, "Default model when using direct Codex API (`codex_api`) transport", Some(ReasoningEffort::Medium)),
            ],
            efforts: vec![ReasoningEffort::Minimal, ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::XHigh, ReasoningEffort::Max],
            effort_tier_map: None, default_model: "codex/gpt-6.2-sol".to_string(), default_effort: Some(ReasoningEffort::High),
            models_source: None, models_refreshed_at: None, models_fingerprint: None,
        }.with_models_from_options(),
        ProviderModelPreset {
            provider: AgentProvider::Gemini, label: "Gemini API".to_string(), default_transport: AgentTransport::GeminiApi, supported_transports: vec![AgentTransport::GeminiApi, AgentTransport::McpStreamableHttp], models: Vec::new(),
            model_options: vec![
                static_model_option("gemini-2.5-pro", "Gemini 2.5 Pro", Some("pro"), "Flagship Gemini 2.5 Pro model for complex reasoning and coding", Some(ReasoningEffort::High)),
                static_model_option(DEFAULT_GEMINI_MODEL, "Gemini 2.5 Flash", Some("flash"), "Fast balanced Gemini 2.5 Flash model (default Gemini API model)", Some(ReasoningEffort::Medium)),
                static_model_option("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite", Some("flash_lite"), "Lightweight ultra-fast Gemini 2.5 Flash-Lite model", Some(ReasoningEffort::Minimal)),
            ],
            efforts: vec![ReasoningEffort::Minimal, ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::Max], effort_tier_map: None, default_model: DEFAULT_GEMINI_MODEL.to_string(), default_effort: Some(ReasoningEffort::Medium),
            models_source: None, models_refreshed_at: None, models_fingerprint: None,
        }.with_models_from_options(),
        ProviderModelPreset {
            provider: AgentProvider::Claude, label: "Claude / External MCP".to_string(), default_transport: AgentTransport::McpStreamableHttp, supported_transports: vec![AgentTransport::McpStreamableHttp, AgentTransport::McpStdio], models: Vec::new(),
            model_options: vec![
                static_model_option("claude-sonnet-4", "Claude Sonnet 4", None, "Balanced Claude Sonnet 4 model (default)", Some(ReasoningEffort::High)),
                static_model_option("claude-opus-4", "Claude Opus 4", None, "High-capability Claude Opus 4 model", Some(ReasoningEffort::High)),
            ],
            efforts: vec![ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::Max], effort_tier_map: None, default_model: "claude-sonnet-4".to_string(), default_effort: Some(ReasoningEffort::High),
            models_source: None, models_refreshed_at: None, models_fingerprint: None,
        }.with_models_from_options(),
        ProviderModelPreset {
            provider: AgentProvider::Custom, label: "Custom MCP Client".to_string(), default_transport: AgentTransport::McpStreamableHttp,
            supported_transports: vec![AgentTransport::McpStreamableHttp, AgentTransport::McpStdio, AgentTransport::InProcess], models: vec![], model_options: vec![],
            efforts: vec![ReasoningEffort::Minimal, ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::XHigh, ReasoningEffort::Max], effort_tier_map: None, default_model: String::new(), default_effort: None,
            models_source: None, models_refreshed_at: None, models_fingerprint: None,
        },
    ]
}

fn apply_codex_discovery_to_presets(
    presets: &mut [ProviderModelPreset],
    codex_available: bool,
    discovery: &lokiro_runtime::CodexDiscoverySnapshot,
) {
    let Some(codex_preset) = presets.iter_mut().find(|p| p.provider == AgentProvider::Codex) else {
        return;
    };
    if codex_available {
        codex_preset.default_transport = AgentTransport::CodexAppServer;
        codex_preset.supported_transports = vec![
            AgentTransport::CodexAppServer,
            AgentTransport::CodexExec,
            AgentTransport::McpStreamableHttp,
            AgentTransport::McpStdio,
            AgentTransport::CodexApi,
        ];
    }

    let visible: Vec<&lokiro_runtime::CodexDiscoveredModel> = discovery
        .models
        .iter()
        .filter(|m| !m.hidden && !m.model.trim().is_empty())
        .collect();
    if visible.is_empty() {
        return;
    }

    let mut model_options = Vec::with_capacity(visible.len());
    let mut supported_efforts = Vec::new();
    for m in &visible {
        let label = if m.display_name.trim().is_empty() {
            m.model.clone()
        } else {
            m.display_name.clone()
        };
        let description = if m.description.trim().is_empty() {
            format!("Codex model {label}")
        } else {
            m.description.clone()
        };
        for eff in m.parsed_supported_efforts() {
            if !supported_efforts.contains(&eff) {
                supported_efforts.push(eff);
            }
        }
        model_options.push(ProviderModelOption {
            id: m.model.clone(),
            label,
            mapped_tier: None,
            description,
            tier: None,
            kind: Some("model".to_string()),
            maps_to: m.upgrade.as_ref().map(|u| format!("upgrade -> {u}")),
            default_effort: m.parsed_default_effort().or(Some(ReasoningEffort::High)),
            is_default: m.is_default.then_some(true),
            deprecated: None,
            source: None,
        });
    }

    let default_entry = visible.iter().copied().find(|m| m.is_default).unwrap_or(visible[0]);
    codex_preset.model_options = model_options;
    codex_preset.models = codex_preset.model_options.iter().map(|opt| opt.id.clone()).collect();
    codex_preset.default_model = default_entry.model.clone();
    codex_preset.default_effort = default_entry.parsed_default_effort().or(Some(ReasoningEffort::High));
    if !supported_efforts.is_empty() {
        let ordered = [
            ReasoningEffort::Minimal,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::XHigh,
            ReasoningEffort::Max,
        ];
        codex_preset.efforts = ordered
            .into_iter()
            .filter(|e| supported_efforts.contains(e))
            .collect();
    }
}

pub(super) async fn build_connectors_status(
    root_path: &Path, port: u16, profiles: Vec<ConnectorProfile>, binding: Option<&WorkspaceAntigravityBinding>, session: &AntigravitySessionInfo,
    agy_catalog: &crate::antigravity_models::AntigravityModelCatalog, refresh: bool,
) -> ConnectorsStatusResponse {
    let (health, codex_discovery) = tokio::join!(
        async {
            if refresh {
                lokiro_runtime::detect_local_runtimes_with_refresh(true).await
            } else {
                detect_local_runtimes().await
            }
        },
        lokiro_runtime::probe_codex_discovery(refresh),
    );
    let config_path = root_path.join(".agents").join("mcp_config.json");
    let config_exists_text = tokio::fs::read_to_string(&config_path).await.ok();
    let antigravity_configured = config_exists_text.as_deref().is_some_and(|raw| raw.contains("lokiro"));

    let rendered = serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config(port)).unwrap_or_default();

    let mut env_keys = HashMap::new();
    env_keys.insert("OPENAI_API_KEY".to_string(), health.openai_api_key_present);
    env_keys.insert("GEMINI_API_KEY".to_string(), health.gemini_api_key_present);

    let codex_detail = if health.codex.available {
        codex_discovery.subscription.detail_summary()
    } else {
        "Official Codex CLI / App-Server (not detected on PATH)".to_string()
    };
    let mut provider_presets = provider_presets_with_antigravity_catalog(agy_catalog);
    apply_codex_discovery_to_presets(&mut provider_presets, health.codex.available, &codex_discovery);

    ConnectorsStatusResponse {
        mcp_http_url: AntigravityConnector::mcp_url(port), antigravity_config_path: Some(config_path.to_string_lossy().into_owned()), antigravity_configured,
        antigravity_config_json: config_exists_text.unwrap_or(rendered), codex_mcp_add_command: AntigravityConnector::codex_mcp_add_command(port),
        runtimes: vec![
            RuntimeToolHealth { name: "git", available: health.git.available, version: health.git.version, path: health.git.path.map(|p| p.to_string_lossy().into_owned()), detail: None },
            RuntimeToolHealth { name: "codex", available: health.codex.available, version: health.codex.version, path: health.codex.path.map(|p| p.to_string_lossy().into_owned()), detail: Some(codex_detail) },
            RuntimeToolHealth { name: "agy", available: health.agy.available, version: health.agy.version, path: health.agy.path.map(|p| p.to_string_lossy().into_owned()), detail: Some("Antigravity CLI (`agy`)".to_string()) },
            RuntimeToolHealth {
                name: "antigravity-conversation", available: health.antigravity_conversation.available
                    || (session.ls_base_url.is_some() && session.csrf_token.is_some())
                    || agy_catalog.available,
                version: health.antigravity_conversation.version, path: None, detail: Some("Official Antigravity ConversationService (Active Session Env)".to_string()),
            },
        ],
        env_keys, profiles, provider_presets, antigravity_project_id: binding.and_then(|b| b.antigravity_project_id.clone()),
        host_antigravity_project_id: binding.and_then(|b| b.host_antigravity_project_id.clone()).or_else(|| session.host_project_id.clone()),
        host_workspace_root: binding.and_then(|b| b.host_workspace_root.clone()).or_else(|| session.host_workspace_root.clone()), project_binding_status: binding.map(|b| b.status), project_binding_warning: binding.and_then(|b| b.warning.clone()),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateConnectorProfileRequest {
    name: String, provider: AgentProvider, transport: AgentTransport, model: Option<String>, effort: Option<ReasoningEffort>,
    #[serde(default)] roles: Vec<String>,
    mcp_server_name: Option<String>, custom_mcp_url: Option<String>,
    #[serde(default)] extra_config: Value,
    enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct UpdateConnectorProfileRequest {
    name: Option<String>, provider: Option<AgentProvider>, transport: Option<AgentTransport>,
    #[serde(default, deserialize_with = "deserialize_double_option")] model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] effort: Option<Option<ReasoningEffort>>,
    roles: Option<Vec<String>>, mcp_server_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")] custom_mcp_url: Option<Option<String>>,
    extra_config: Option<Value>, enabled: Option<bool>,
}

pub(super) async fn list_workspace_connector_profiles(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<ConnectorProfile>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_connector_profiles(&id).await?))
}

pub(super) async fn create_workspace_connector_profile(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<CreateConnectorProfileRequest>,
) -> ApiResult<(StatusCode, Json<ConnectorProfile>)> {
    let _ = state.store.get_workspace(&id).await?;
    let now = Utc::now();
    let profile = ConnectorProfile {
        id: Uuid::new_v4().to_string(), workspace_id: id, name: req.name.trim().to_string(), provider: req.provider, transport: req.transport, model: req.model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty()), effort: req.effort, roles: req.roles,
        mcp_server_name: req.mcp_server_name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "lokiro".to_string()), custom_mcp_url: req.custom_mcp_url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()),
        extra_config: if req.extra_config.is_null() { Value::Object(Default::default()) } else { req.extra_config }, enabled: req.enabled.unwrap_or(true), created_at: now, updated_at: now,
    };
    let created = state.store.create_connector_profile(profile).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub(super) async fn update_connector_profile(
    State(state): State<AppState>, AxumPath(profile_id): AxumPath<String>, Json(req): Json<UpdateConnectorProfileRequest>,
) -> ApiResult<Json<ConnectorProfile>> {
    let updated = state.store.update_connector_profile(
            &profile_id,
            ConnectorProfilePatch {
                name: req.name, provider: req.provider, transport: req.transport, model: req.model, effort: req.effort, roles: req.roles, mcp_server_name: req.mcp_server_name,
                custom_mcp_url: req.custom_mcp_url, extra_config: req.extra_config, enabled: req.enabled,
            },
        ).await?;
    Ok(Json(updated))
}

pub(super) async fn delete_connector_profile(State(state): State<AppState>, AxumPath(profile_id): AxumPath<String>) -> ApiResult<StatusCode> {
    state.store.delete_connector_profile(&profile_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct InitConnectorsRequest {
    workspace_id: Option<String>, workspace_path: Option<String>, port: Option<u16>, mcp_url: Option<String>, mcp_server_name: Option<String>, provider: Option<AgentProvider>,
    transport: Option<AgentTransport>, model: Option<String>, effort: Option<ReasoningEffort>,
    #[serde(default)] roles: Vec<String>,
    agent_name: Option<String>,
    #[allow(dead_code)] include_stdio: Option<bool>,
    write: Option<bool>,
}

#[derive(Debug, Serialize)]
pub(super) struct InitConnectorsResponse {
    config_path: String, antigravity_config_json: String, generic_mcp_config_json: String, codex_mcp_add_command: String, codex_launch_command: String, agent_bootstrap_prompt: String, written: bool,
}

pub(super) async fn init_workspace_connectors(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, body: Option<Json<InitConnectorsRequest>>,
) -> ApiResult<Json<InitConnectorsResponse>> {
    let ws = state.store.get_workspace(&id).await?;
    let mut req = body.map(|Json(b)| b).unwrap_or_default();
    if req.workspace_id.is_none() { req.workspace_id = Some(id); }
    let port = resolve_port(req.port, req.mcp_url.as_deref(), state.http_port);
    let write = req.write.unwrap_or(true);
    execute_connectors_init(&ws.id, Path::new(&ws.root_path), port, write, &req).await
}

pub(super) async fn generate_connectors(State(state): State<AppState>, body: Option<Json<InitConnectorsRequest>>) -> ApiResult<Json<InitConnectorsResponse>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let (ws_id, root) = if let Some(ws_id) = req.workspace_id.as_deref() {
        let ws = state.store.get_workspace(ws_id).await?;
        (ws.id, PathBuf::from(ws.root_path))
    } else if let Some(path) = req.workspace_path.as_deref() {
        ("default".to_string(), PathBuf::from(path))
    } else if let Some(first) = state.store.list_workspaces().await?.into_iter().next() {
        (first.id, PathBuf::from(first.root_path))
    } else { ("default".to_string(), std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))) };
    let port = resolve_port(req.port, req.mcp_url.as_deref(), state.http_port);
    let write = req.write.unwrap_or(true);
    execute_connectors_init(&ws_id, &root, port, write, &req).await
}

pub(super) async fn execute_connectors_init(workspace_id: &str, root: &Path, port: u16, write: bool, req: &InitConnectorsRequest) -> ApiResult<Json<InitConnectorsResponse>> {
    let alias = req.mcp_server_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("lokiro");
    let custom_url = req.mcp_url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    let effective_url = custom_url.map(ToString::to_string).unwrap_or_else(|| AntigravityConnector::mcp_url(port));
    let model = req.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let provider = req.provider.unwrap_or(AgentProvider::Antigravity);
    let transport = req.transport.unwrap_or(AgentTransport::McpStreamableHttp);
    let agent_name = req.agent_name.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(alias);

    let (config_path, config_json, written) = if write && alias == "lokiro" && custom_url.is_none() {
        let written_path = AntigravityConnector::write_mcp_config(root, port).await?;
        let content = tokio::fs::read_to_string(&written_path).await.unwrap_or_else(|_| { serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config(port)).unwrap_or_default() });
        (written_path, content, true)
    } else {
        let path = root.join(".agents").join("mcp_config.json");
        let rendered = AntigravityConnector::render_mcp_config_with_options(port, alias, custom_url, model, req.effort);
        let content = serde_json::to_string_pretty(&rendered).unwrap_or_default();
        if write {
            if let Some(parent) = path.parent() { let _ = tokio::fs::create_dir_all(parent).await; }
            tokio::fs::write(&path, format!("{content}\n")).await.map_err(|e| LokiroError::Runtime(format!("failed to write {}: {e}", path.display())))?;
            (path, content, true)
        } else { (path, content, false) }
    };

    let generic_mcp_config_json = serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config_with_options(port, alias, custom_url, model, req.effort)).unwrap_or_default();

    let codex_mcp_add_command =
        AntigravityConnector::codex_mcp_add_command_for(port, alias, custom_url);
    let codex_launch_command = AntigravityConnector::codex_launch_command(model, req.effort, None);
    let agent_bootstrap_prompt = AntigravityConnector::render_agent_bootstrap_prompt(workspace_id, agent_name, provider, transport, model, req.effort, &req.roles, &effective_url);

    Ok(Json(InitConnectorsResponse { config_path: config_path.to_string_lossy().into_owned(), antigravity_config_json: config_json, generic_mcp_config_json, codex_mcp_add_command, codex_launch_command, agent_bootstrap_prompt, written }))
}

pub(super) fn resolve_port(explicit_port: Option<u16>, mcp_url: Option<&str>, fallback: u16) -> u16 {
    if let Some(p) = explicit_port { return p; }
    if let Some(url) = mcp_url
        && let Some(rest) = url.rsplit(':').next()
        && let Some(port_part) = rest.split('/').next()
        && let Ok(parsed) = port_part.parse::<u16>()
    { return parsed; }
    fallback
}
