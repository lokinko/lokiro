use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct OptionalWorkspaceQuery { workspace_id: Option<String> }
pub(super) async fn list_workspace_agents(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<AgentInfo>>> { let _ = s.store.get_workspace(&id).await?; Ok(Json(s.store.list_agents(&id).await?)) }
pub(super) async fn list_all_agents(State(s): State<AppState>, Query(q): Query<OptionalWorkspaceQuery>) -> ApiResult<Json<Vec<AgentInfo>>> {
    Ok(Json(collect_across_workspaces(&s, q.workspace_id, |ws| { let st = s.store.clone(); async move { st.list_agents(&ws).await } }).await?))
}
pub(super) async fn list_workspace_leases(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<FileLease>>> { let _ = s.store.get_workspace(&id).await?; Ok(Json(s.store.list_active_leases(&id).await?)) }
pub(super) async fn list_all_leases(State(s): State<AppState>, Query(q): Query<OptionalWorkspaceQuery>) -> ApiResult<Json<Vec<FileLease>>> {
    Ok(Json(collect_across_workspaces(&s, q.workspace_id, |ws| { let st = s.store.clone(); async move { st.list_active_leases(&ws).await } }).await?))
}
pub(super) async fn release_lease(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<StatusCode> { s.store.release_lease(&id, "human_director").await?; let _ = s.lease_mgr.release_by_id(&id); Ok(StatusCode::NO_CONTENT) }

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
#[derive(Debug, Serialize)]
pub(super) struct ConnectorsStatusResponse {
    mcp_http_url: String, antigravity_config_path: Option<String>, antigravity_configured: bool, antigravity_config_json: String,
    codex_mcp_add_command: String, runtimes: Vec<RuntimeToolHealth>, env_keys: HashMap<String, bool>,
    profiles: Vec<ConnectorProfile>, provider_presets: Vec<ProviderModelPreset>, #[serde(flatten)] binding: BindingSummaryFields,
}
#[derive(Debug, Deserialize)]
pub(super) struct ConnectorsStatusQuery { workspace_id: Option<String>, workspace_path: Option<String>, refresh: Option<bool> }

async fn resolve_target_workspace(state: &AppState, ws_id: Option<&str>, ws_path: Option<&str>, normalize: bool) -> ApiResult<(Option<Workspace>, PathBuf)> {
    let to_root = |p: &str| PathBuf::from(if normalize { resolve_local_workspace_root_path(p) } else { p.to_string() });
    if let Some(id) = ws_id { let ws = state.store.get_workspace(id).await?; let r = to_root(&ws.root_path); return Ok((Some(ws), r)); }
    if let Some(path) = ws_path { return Ok((None, to_root(path))); }
    if let Some(first) = state.store.list_workspaces().await?.into_iter().next() { let r = to_root(&first.root_path); return Ok((Some(first), r)); }
    Ok((None, std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))))
}

pub(super) async fn get_antigravity_models(
    State(state): State<AppState>, Query(q): Query<RefreshQuery>,
) -> ApiResult<Json<AntigravityModelsResponse>> {
    let refresh = q.refresh.unwrap_or(false);
    let session = resolve_antigravity_session_info(&state).await;
    let catalog = crate::antigravity_models::resolve_antigravity_model_catalog_for_session(&session, refresh).await;
    crate::antigravity_models::observe_antigravity_models_catalog(&state, &catalog).await;
    Ok(Json(build_antigravity_models_response(&catalog)))
}

async fn build_status_for_workspace(state: &AppState, ws_opt: Option<&Workspace>, root: &Path, refresh: bool) -> ApiResult<Json<ConnectorsStatusResponse>> {
    let session = resolve_antigravity_session_info(state).await;
    let ((profiles, binding), agy_catalog) = tokio::try_join!(
        async {
            if let Some(ws) = ws_opt {
                let (profs, (_, projects)) = tokio::try_join!(
                    async { state.store.list_connector_profiles(&ws.id).await.map_err(ApiError::from) },
                    async { Ok::<_, ApiError>(discover_antigravity_projects_from_ls_with_options(&session, refresh).await) },
                )?;
                Ok::<_, ApiError>((profs, Some(session.eval_binding(ws, &projects))))
            } else {
                Ok::<_, ApiError>((Vec::new(), None))
            }
        },
        async { Ok::<_, ApiError>(crate::antigravity_models::resolve_antigravity_model_catalog_for_session(&session, refresh).await) },
    )?;
    crate::antigravity_models::observe_antigravity_models_catalog(state, &agy_catalog).await;
    let effective_root = binding.as_ref().map_or(root, |b| Path::new(&b.normalized_root_path));
    Ok(Json(build_connectors_status(effective_root, state.http_port, profiles, binding.as_ref(), &session, &agy_catalog, refresh).await))
}

pub(super) async fn get_workspace_connectors_status(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<RefreshQuery>) -> ApiResult<Json<ConnectorsStatusResponse>> {
    let ws = s.store.get_workspace(&id).await?;
    build_status_for_workspace(&s, Some(&ws), Path::new(&ws.root_path), q.refresh.unwrap_or(false)).await
}

pub(super) async fn get_global_connectors_status(State(s): State<AppState>, Query(q): Query<ConnectorsStatusQuery>) -> ApiResult<Json<ConnectorsStatusResponse>> {
    let (ws_opt, root) = resolve_target_workspace(&s, q.workspace_id.as_deref(), q.workspace_path.as_deref(), true).await?;
    build_status_for_workspace(&s, ws_opt.as_ref(), &root, q.refresh.unwrap_or(false)).await
}

fn antigravity_effort_tier_map() -> BTreeMap<String, String> {
    ANTIGRAVITY_SUPPORTED_EFFORTS
        .iter()
        .map(|effort| (effort.as_str().to_string(), antigravity_tier_for_effort(Some(*effort)).as_str().to_string()))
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

type StaticOpt = (&'static str, &'static str, Option<&'static str>, &'static str, Option<ReasoningEffort>);
fn static_preset(provider: AgentProvider, label: &'static str, transports: &[AgentTransport], options: &[StaticOpt], efforts: &[ReasoningEffort], default_idx: Option<usize>) -> ProviderModelPreset {
    ProviderModelPreset {
        provider, label: label.to_string(), default_transport: transports[0], supported_transports: transports.to_vec(),
        models: options.iter().map(|&(id, ..)| id.to_string()).collect(),
        model_options: options.iter().map(|&(id, lbl, tier, desc, effort)| ProviderModelOption {
            id: id.to_string(), label: lbl.to_string(), mapped_tier: tier.map(ToString::to_string), description: desc.to_string(),
            tier: tier.map(ToString::to_string), kind: Some("model".to_string()), maps_to: None, default_effort: effort,
            is_default: None, deprecated: None, source: None,
        }).collect(),
        efforts: efforts.to_vec(), effort_tier_map: None, default_model: default_idx.map_or_else(String::new, |i| options[i].0.to_string()), default_effort: default_idx.and_then(|i| options[i].4),
        models_source: None, models_refreshed_at: None, models_fingerprint: None,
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
    use {AgentProvider as P, AgentTransport as T, ReasoningEffort as E};
    let all_efforts = &[E::Minimal, E::Low, E::Medium, E::High, E::XHigh, E::Max];
    vec![
        build_antigravity_preset_from_catalog(agy_catalog),
        static_preset(P::Codex, "Codex (Subscription CLI / App-Server / API)", &[T::McpStreamableHttp, T::McpStdio, T::CodexAppServer, T::CodexExec, T::CodexApi], &[
            ("codex/gpt-6.2-sol", "Codex GPT-6.2 Sol", None, "Default Codex flagship coding model", Some(E::High)),
            ("gpt-6.1-sol", "GPT-6.1 Sol", None, "Previous Codex 6.1 Sol model", Some(E::High)),
            ("gpt-5-codex", "GPT-5 Codex", None, "GPT-5 Codex software engineering model", Some(E::High)),
            ("o3", "OpenAI o3", None, "Deep reasoning OpenAI o3 model", Some(E::High)),
            (DEFAULT_CODEX_API_MODEL, "GPT-4.1 (Codex API Default)", None, "Default model when using direct Codex API (`codex_api`) transport", Some(E::Medium)),
        ], all_efforts, Some(0)),
        static_preset(P::Gemini, "Gemini API", &[T::GeminiApi, T::McpStreamableHttp], &[
            ("gemini-2.5-pro", "Gemini 2.5 Pro", Some("pro"), "Flagship Gemini 2.5 Pro model for complex reasoning and coding", Some(E::High)),
            (DEFAULT_GEMINI_MODEL, "Gemini 2.5 Flash", Some("flash"), "Fast balanced Gemini 2.5 Flash model (default Gemini API model)", Some(E::Medium)),
            ("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite", Some("flash_lite"), "Lightweight ultra-fast Gemini 2.5 Flash-Lite model", Some(E::Minimal)),
        ], &[E::Minimal, E::Low, E::Medium, E::High, E::Max], Some(1)),
        static_preset(P::Claude, "Claude / External MCP", &[T::McpStreamableHttp, T::McpStdio], &[
            ("claude-sonnet-4", "Claude Sonnet 4", None, "Balanced Claude Sonnet 4 model (default)", Some(E::High)),
            ("claude-opus-4", "Claude Opus 4", None, "High-capability Claude Opus 4 model", Some(E::High)),
        ], &[E::Low, E::Medium, E::High, E::Max], Some(0)),
        static_preset(P::Custom, "Custom MCP Client", &[T::McpStreamableHttp, T::McpStdio, T::InProcess], &[], all_efforts, None),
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
    let config_text = tokio::fs::read_to_string(&config_path).await.ok();
    let antigravity_configured = config_text.as_deref().is_some_and(|raw| raw.contains("lokiro"));
    let rendered = serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config(port)).unwrap_or_default();
    let mk = |name, b: RuntimeBinaryStatus, detail: Option<&str>| RuntimeToolHealth {
        name, available: b.available, version: b.version, path: b.path.map(|p| p.to_string_lossy().into_owned()), detail: detail.map(ToString::to_string),
    };
    let conv_ok = health.antigravity_conversation.available
        || (session.ls_base_url.is_some() && session.csrf_token.is_some())
        || agy_catalog.available;
    let codex_detail = if health.codex.available {
        codex_discovery.subscription.detail_summary()
    } else {
        "Official Codex CLI / App-Server (not detected on PATH)".to_string()
    };
    let mut provider_presets = provider_presets_with_antigravity_catalog(agy_catalog);
    apply_codex_discovery_to_presets(&mut provider_presets, health.codex.available, &codex_discovery);

    ConnectorsStatusResponse {
        mcp_http_url: AntigravityConnector::mcp_url(port), antigravity_config_path: Some(config_path.to_string_lossy().into_owned()),
        antigravity_configured, antigravity_config_json: config_text.unwrap_or(rendered), codex_mcp_add_command: AntigravityConnector::codex_mcp_add_command(port),
        runtimes: vec![
            mk("git", health.git, None), mk("codex", health.codex, Some(codex_detail.as_str())), mk("agy", health.agy, Some("Antigravity CLI (`agy`)")),
            RuntimeToolHealth { name: "antigravity-conversation", available: conv_ok, version: health.antigravity_conversation.version, path: None, detail: Some("Official Antigravity ConversationService (Active Session Env)".to_string()) },
        ],
        env_keys: HashMap::from([("OPENAI_API_KEY".to_string(), health.openai_api_key_present), ("GEMINI_API_KEY".to_string(), health.gemini_api_key_present)]),
        profiles, provider_presets, binding: BindingSummaryFields::from_binding(binding, Some(session)),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateConnectorProfileRequest {
    name: String, provider: AgentProvider, transport: AgentTransport, model: Option<String>, effort: Option<ReasoningEffort>,
    #[serde(default)] roles: Vec<String>, mcp_server_name: Option<String>, custom_mcp_url: Option<String>, #[serde(default)] extra_config: Value, enabled: Option<bool>,
}
#[derive(Debug, Deserialize)]
pub(super) struct UpdateConnectorProfileRequest {
    name: Option<String>, provider: Option<AgentProvider>, transport: Option<AgentTransport>,
    #[serde(default, deserialize_with = "deserialize_double_option")] model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] effort: Option<Option<ReasoningEffort>>,
    roles: Option<Vec<String>>, mcp_server_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")] custom_mcp_url: Option<Option<String>>, extra_config: Option<Value>, enabled: Option<bool>,
}
pub(super) async fn list_workspace_connector_profiles(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<ConnectorProfile>>> { let _ = s.store.get_workspace(&id).await?; Ok(Json(s.store.list_connector_profiles(&id).await?)) }
pub(super) async fn create_workspace_connector_profile(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<CreateConnectorProfileRequest>) -> ApiResult<(StatusCode, Json<ConnectorProfile>)> {
    let (_ws, now) = (s.store.get_workspace(&id).await?, Utc::now());
    let profile = ConnectorProfile {
        id: Uuid::new_v4().to_string(), workspace_id: id, name: req.name.trim().to_string(), provider: req.provider, transport: req.transport,
        model: trim_opt(req.model), effort: req.effort, roles: req.roles, mcp_server_name: trim_opt(req.mcp_server_name).unwrap_or_else(|| "lokiro".to_string()),
        custom_mcp_url: trim_opt(req.custom_mcp_url), extra_config: if req.extra_config.is_null() { Value::Object(Default::default()) } else { req.extra_config },
        enabled: req.enabled.unwrap_or(true), created_at: now, updated_at: now,
    };
    Ok((StatusCode::CREATED, Json(s.store.create_connector_profile(profile).await?)))
}
pub(super) async fn update_connector_profile(State(s): State<AppState>, AxumPath(pid): AxumPath<String>, Json(req): Json<UpdateConnectorProfileRequest>) -> ApiResult<Json<ConnectorProfile>> {
    Ok(Json(s.store.update_connector_profile(&pid, ConnectorProfilePatch {
        name: req.name, provider: req.provider, transport: req.transport, model: req.model, effort: req.effort,
        roles: req.roles, mcp_server_name: req.mcp_server_name, custom_mcp_url: req.custom_mcp_url, extra_config: req.extra_config, enabled: req.enabled,
    }).await?))
}
pub(super) async fn delete_connector_profile(State(s): State<AppState>, AxumPath(pid): AxumPath<String>) -> ApiResult<StatusCode> { s.store.delete_connector_profile(&pid).await?; Ok(StatusCode::NO_CONTENT) }

#[derive(Debug, Deserialize, Default)]
pub(super) struct InitConnectorsRequest {
    workspace_id: Option<String>, workspace_path: Option<String>, port: Option<u16>, mcp_url: Option<String>, mcp_server_name: Option<String>,
    provider: Option<AgentProvider>, transport: Option<AgentTransport>, model: Option<String>, effort: Option<ReasoningEffort>,
    #[serde(default)] roles: Vec<String>, agent_name: Option<String>, #[allow(dead_code)] include_stdio: Option<bool>, write: Option<bool>,
}
#[derive(Debug, Serialize)]
pub(super) struct InitConnectorsResponse {
    config_path: String, antigravity_config_json: String, generic_mcp_config_json: String,
    codex_mcp_add_command: String, codex_launch_command: String, agent_bootstrap_prompt: String, written: bool,
}
pub(super) async fn init_workspace_connectors(State(s): State<AppState>, AxumPath(id): AxumPath<String>, body: Option<Json<InitConnectorsRequest>>) -> ApiResult<Json<InitConnectorsResponse>> {
    let (ws, req) = (s.store.get_workspace(&id).await?, body.map(|Json(b)| b).unwrap_or_default());
    execute_connectors_init(&ws.id, Path::new(&ws.root_path), resolve_port(req.port, req.mcp_url.as_deref(), s.http_port), req.write.unwrap_or(true), &req).await
}
pub(super) async fn generate_connectors(State(s): State<AppState>, body: Option<Json<InitConnectorsRequest>>) -> ApiResult<Json<InitConnectorsResponse>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let (ws_opt, root) = resolve_target_workspace(&s, req.workspace_id.as_deref(), req.workspace_path.as_deref(), false).await?;
    let ws_id = ws_opt.map_or_else(|| "default".to_string(), |w| w.id);
    execute_connectors_init(&ws_id, &root, resolve_port(req.port, req.mcp_url.as_deref(), s.http_port), req.write.unwrap_or(true), &req).await
}
async fn execute_connectors_init(workspace_id: &str, root: &Path, port: u16, write: bool, req: &InitConnectorsRequest) -> ApiResult<Json<InitConnectorsResponse>> {
    let (alias, custom_url, model) = (trim_opt_str(req.mcp_server_name.as_deref()).unwrap_or("lokiro"), trim_opt_str(req.mcp_url.as_deref()), trim_opt_str(req.model.as_deref()));
    let effective_url = custom_url.map_or_else(|| AntigravityConnector::mcp_url(port), ToString::to_string);
    let generic_mcp_config_json = serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config_with_options(port, alias, custom_url, model, req.effort)).unwrap_or_default();
    let (config_path, config_json, written) = if write && alias == "lokiro" && custom_url.is_none() {
        let p = AntigravityConnector::write_mcp_config(root, port).await?;
        let c = tokio::fs::read_to_string(&p).await.unwrap_or_else(|_| serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config(port)).unwrap_or_default());
        (p, c, true)
    } else {
        let path = root.join(".agents").join("mcp_config.json");
        if write {
            if let Some(parent) = path.parent() { let _ = tokio::fs::create_dir_all(parent).await; }
            tokio::fs::write(&path, format!("{generic_mcp_config_json}\n")).await.map_err(|e| LokiroError::Runtime(format!("failed to write {}: {e}", path.display())))?;
        }
        (path, generic_mcp_config_json.clone(), write)
    };
    Ok(Json(InitConnectorsResponse {
        config_path: config_path.to_string_lossy().into_owned(), antigravity_config_json: config_json, generic_mcp_config_json,
        codex_mcp_add_command: AntigravityConnector::codex_mcp_add_command_for(port, alias, custom_url),
        codex_launch_command: AntigravityConnector::codex_launch_command(model, req.effort, None),
        agent_bootstrap_prompt: AntigravityConnector::render_agent_bootstrap_prompt(
            workspace_id, trim_opt_str(req.agent_name.as_deref()).unwrap_or(alias),
            req.provider.unwrap_or(AgentProvider::Antigravity), req.transport.unwrap_or(AgentTransport::McpStreamableHttp), model, req.effort, &req.roles, &effective_url,
        ),
        written,
    }))
}
fn resolve_port(explicit: Option<u16>, mcp_url: Option<&str>, fallback: u16) -> u16 { explicit.or_else(|| mcp_url?.rsplit(':').next()?.split('/').next()?.parse().ok()).unwrap_or(fallback) }
