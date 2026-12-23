use super::*;

// =============================================================================
// Workspaces & Antigravity Project Binding
// =============================================================================

// PARENT_ROLLUP_SWAP: Once `Workspace.default_execution_mode` lands in `lokiro-core`/`lokiro-store`,
// remove `WorkspaceWithExecutionMode` and serialize `Workspace` directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkspaceWithExecutionMode {
    #[serde(flatten)]
    pub(super) workspace: Workspace,
    #[serde(default)]
    pub(super) default_execution_mode: ExecutionMode,
}

pub(super) async fn attach_workspace_execution_mode(
    state: &AppState,
    workspace: Workspace,
) -> WorkspaceWithExecutionMode {
    let default_execution_mode = orchestrator::resolve_workspace_execution_mode(state, &workspace.id).await;
    WorkspaceWithExecutionMode { workspace, default_execution_mode }
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateWorkspaceRequest {
    name: String, root_path: String, description: Option<String>, default_isolation: Option<IsolationMode>,
    #[serde(default)] default_run_mode: Option<RunMode>,
    #[serde(default, alias = "execution_mode")] default_execution_mode: Option<ExecutionMode>,
    antigravity_project_id: Option<String>,
    #[serde(default)] resolve_existing: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct UpdateWorkspaceRequest {
    name: Option<String>, root_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")] description: Option<Option<String>>,
    default_isolation: Option<IsolationMode>,
    #[serde(default)] default_run_mode: Option<RunMode>,
    #[serde(default, alias = "execution_mode")] default_execution_mode: Option<ExecutionMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")] antigravity_project_id: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResolveWorkspaceRequest {
    root_path: String, name: Option<String>, description: Option<String>, default_isolation: Option<IsolationMode>,
    #[serde(default)] default_run_mode: Option<RunMode>,
    #[serde(default, alias = "execution_mode")] default_execution_mode: Option<ExecutionMode>,
    antigravity_project_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct AntigravityProjectsResponse {
    available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] host_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] host_workspace_root: Option<String>,
    projects: Vec<AntigravityProjectDescriptor>, workspace_bindings: Vec<WorkspaceAntigravityBinding>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct AntigravityProjectsQuery { refresh: Option<bool> }

#[derive(Debug, Default, Deserialize)]
pub(super) struct ResolveWorkspaceProjectRequest {
    #[serde(default, deserialize_with = "deserialize_double_option")] antigravity_project_id: Option<Option<String>>,
    create_if_missing: Option<bool>,
    refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ResolveWorkspaceProjectResponse {
    workspace: WorkspaceWithExecutionMode, binding: WorkspaceAntigravityBinding, resolved: bool, created_project: bool, source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ResolveWorkspaceResponse { workspace: WorkspaceWithExecutionMode, created: bool, normalized_root_path: String }

#[derive(Debug, Deserialize)]
pub(super) struct CreateTaskByPathRequest {
    pub(super) working_path: String,
    pub(super) workspace_name: Option<String>,
    pub(super) workspace_description: Option<String>,
    pub(super) default_isolation: Option<IsolationMode>,
    #[serde(default)] pub(super) default_run_mode: Option<RunMode>,
    #[serde(default, alias = "execution_mode")] pub(super) default_execution_mode: Option<ExecutionMode>,
    pub(super) antigravity_project_id: Option<String>,
    #[serde(flatten)] pub(super) task: CreateTaskRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CreateTaskByPathResponse { pub(super) workspace: WorkspaceWithExecutionMode, pub(super) workspace_created: bool, pub(super) normalized_root_path: String, pub(super) task: TaskNode }

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AntigravitySessionInfo {
    pub(crate) ls_base_url: Option<String>,
    pub(crate) csrf_token: Option<String>,
    pub(crate) host_project_id: Option<String>,
    pub(crate) host_workspace_root: Option<String>,
    pub(crate) local_discovery_paths: Option<lokiro_runtime::LocalProjectDiscoveryPaths>,
}

const MAX_LS_PROJECT_DISCOVERY_CACHE_ENTRIES: usize = 64;

type LsDiscoveryCacheValue = (std::time::Instant, (bool, Vec<AntigravityProjectDescriptor>));

fn ls_project_discovery_cache()
-> &'static tokio::sync::RwLock<HashMap<AntigravitySessionInfo, LsDiscoveryCacheValue>> {
    static CACHE: std::sync::OnceLock<
        tokio::sync::RwLock<HashMap<AntigravitySessionInfo, LsDiscoveryCacheValue>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::RwLock::new(HashMap::new()))
}

pub(super) async fn invalidate_antigravity_projects_cache(session: Option<&AntigravitySessionInfo>) {
    {
        let mut guard = ls_project_discovery_cache().write().await;
        if let Some(key) = session {
            guard.remove(key);
        } else {
            guard.clear();
        }
    }
    let local_paths = session.and_then(|s| s.local_discovery_paths.as_ref());
    lokiro_runtime::project_discovery::invalidate_local_project_discovery_cache(local_paths).await;
}

pub(super) fn normalize_ls_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return None; }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.trim_end_matches('/').to_string())
    } else { Some(format!("http://{}", trimmed.trim_end_matches('/'))) }
}

pub(crate) async fn resolve_antigravity_session_info(state: &AppState) -> AntigravitySessionInfo {
    if let Some(ov) = state.antigravity_session_override.read().await.clone() {
        return AntigravitySessionInfo {
            ls_base_url: ov.ls_base_url.as_deref().and_then(normalize_ls_base_url), csrf_token: ov.csrf_token.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string),
            host_project_id: ov.host_project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string), host_workspace_root: ov.host_workspace_root.as_deref().map(resolve_local_workspace_root_path).filter(|s| !s.is_empty()),
            local_discovery_paths: ov.local_discovery_paths,
        };
    }

    if let Some(adapter) = state.antigravity_conversation_override.read().await.clone() {
        return AntigravitySessionInfo {
            ls_base_url: normalize_ls_base_url(adapter.base_url()),
            csrf_token: None,
            host_project_id: adapter.default_project_id().map(ToString::to_string),
            host_workspace_root: adapter
                .host_workspace_root()
                .map(|p| resolve_local_workspace_root_path(&p.to_string_lossy()))
                .filter(|s| !s.is_empty()),
            local_discovery_paths: None,
        };
    }

    AntigravitySessionInfo {
        ls_base_url: std::env::var("ANTIGRAVITY_LS_ADDRESS").ok().as_deref().and_then(normalize_ls_base_url),
        csrf_token: std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()), host_project_id: host_antigravity_project_id(), host_workspace_root: resolve_host_workspace_root(),
        local_discovery_paths: Some(lokiro_runtime::LocalProjectDiscoveryPaths::detect_from_env()),
    }
}

pub(super) async fn call_antigravity_ls_connect(base_url: &str, csrf_token: &str, service: &str, method: &str, body: &Value) -> Result<Value, (Option<reqwest::StatusCode>, String)> {
    let url = format!("{base_url}/{service}/{method}");
    let resp = lokiro_runtime::local_http_client().post(&url).header("Content-Type", "application/json").header("Connect-Protocol-Version", "1").header("x-antigravity-csrf-token", csrf_token).json(body).send().await.map_err(|err| (None, err.to_string()))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() { return Err((Some(status), text)); }
    serde_json::from_str::<Value>(&text).map_err(|err| (Some(status), err.to_string()))
}

pub(super) fn to_project_descriptor(p: lokiro_runtime::AntigravityProjectInfo) -> AntigravityProjectDescriptor {
    AntigravityProjectDescriptor {
        id: p.id,
        name: p.name,
        workspace_paths: p.workspace_paths,
        provider: p.provider,
        source: p.source,
        remote_host: p.remote_host,
    }
}

pub(super) fn enrich_projects_with_host_session(projects: &mut Vec<AntigravityProjectDescriptor>, session: &AntigravitySessionInfo) {
    let Some(host_pid) = session.host_project_id.as_deref().map(str::trim).filter(|s| !s.is_empty() && !is_standalone_antigravity_project_id(s))
    else { return; };
    let host_root = session.host_workspace_root.as_deref().map(normalize_antigravity_project_path).filter(|s| !s.is_empty());

    if let Some(existing) = projects.iter_mut().find(|p| p.id == host_pid) {
        let had_paths = !existing.workspace_paths.is_empty();
        if let Some(ref root) = host_root {
            let key = workspace_path_key(root);
            if !key.is_empty()
                && !existing.workspace_paths.iter().any(|p| workspace_path_key(&normalize_antigravity_project_path(p)) == key)
            { existing.workspace_paths.push(root.clone()); }
            if existing.name == existing.id || !had_paths { existing.name = default_workspace_name_from_path(root); }
        }
        if existing.provider.is_none() {
            existing.provider = Some("antigravity".to_string());
        }
    } else if let Some(root) = host_root {
        projects.push(AntigravityProjectDescriptor {
            id: host_pid.to_string(),
            name: default_workspace_name_from_path(&root),
            workspace_paths: vec![root],
            provider: Some("antigravity".to_string()),
            source: Some("host_env".to_string()),
            remote_host: None,
        });
    }
}

fn merge_descriptor(
    by_id: &mut HashMap<String, usize>,
    projects: &mut Vec<AntigravityProjectDescriptor>,
    incoming: AntigravityProjectDescriptor,
) {
    if let Some(&idx) = by_id.get(&incoming.id) {
        let existing = &mut projects[idx];
        let existing_had_paths = !existing.workspace_paths.is_empty();
        if (existing.name == existing.id || (!existing_had_paths && !incoming.workspace_paths.is_empty()))
            && !incoming.name.is_empty()
            && incoming.name != incoming.id
        {
            existing.name = incoming.name;
        }
        if existing.provider.is_none() && incoming.provider.is_some() {
            existing.provider = incoming.provider;
        }
        if let Some(next_source) = incoming.source {
            let prefer_next = existing.source.is_none()
                || (existing.source.as_deref() == Some("antigravity_ls") && next_source == "antigravity_config");
            if prefer_next {
                existing.source = Some(next_source);
            }
        }
        if existing.remote_host.is_none() && incoming.remote_host.is_some() {
            existing.remote_host = incoming.remote_host;
        }
        for path in incoming.workspace_paths {
            let key = workspace_path_key(&normalize_antigravity_project_path(&path));
            if !key.is_empty()
                && !existing
                    .workspace_paths
                    .iter()
                    .any(|p| workspace_path_key(&normalize_antigravity_project_path(p)) == key)
            {
                existing.workspace_paths.push(path);
            }
        }
    } else {
        by_id.insert(incoming.id.clone(), projects.len());
        projects.push(incoming);
    }
}

async fn probe_ls_projects_rpc(
    base_url: &str,
    csrf: &str,
) -> (bool, Vec<AntigravityProjectDescriptor>) {
    let mut ls_available = false;
    let mut parsed_projects = Vec::new();
    for (svc, method, body, from_convs) in [
        ("product.v1.ProjectService", "ListProjects", json!({}), false),
        ("product.v1.ConversationService", "ListProjects", json!({}), false),
        ("product.v1.ConversationService", "ListConversations", json!({ "pageSize": 100 }), true),
    ] {
        match call_antigravity_ls_connect(base_url, csrf, svc, method, &body).await {
            Ok(val) => {
                ls_available = true;
                parsed_projects = if from_convs {
                    lokiro_runtime::antigravity::parse_projects_from_conversations_response(&val)
                        .into_iter()
                        .filter(|p| !is_standalone_antigravity_project_id(&p.id))
                        .map(to_project_descriptor)
                        .collect()
                } else {
                    lokiro_runtime::antigravity::parse_projects_list_response(&val)
                        .into_iter()
                        .map(to_project_descriptor)
                        .collect()
                };
                break;
            }
            Err((Some(st), err_body))
                if lokiro_runtime::antigravity::is_connect_unimplemented_error(st, &err_body) =>
            {
                if from_convs {
                    ls_available = true;
                }
            }
            Err((None, _)) => break,
            Err(_) => {
                ls_available = true;
                break;
            }
        }
    }
    (ls_available, parsed_projects)
}

#[allow(dead_code)]
pub(super) async fn discover_antigravity_projects_from_ls(
    session: &AntigravitySessionInfo,
) -> (bool, Vec<AntigravityProjectDescriptor>) {
    discover_antigravity_projects_from_ls_with_options(session, false).await
}

pub(super) async fn discover_antigravity_projects_from_ls_with_options(
    session: &AntigravitySessionInfo,
    force_refresh: bool,
) -> (bool, Vec<AntigravityProjectDescriptor>) {
    let ttl = lokiro_runtime::project_discovery::local_project_discovery_cache_ttl();
    if !force_refresh && !ttl.is_zero() {
        let guard = ls_project_discovery_cache().read().await;
        if let Some((ts, cached)) = guard.get(session)
            && ts.elapsed() < ttl
        {
            return cached.clone();
        }
    }

    let ls_fut = async {
        if let (Some(base_url), Some(csrf)) = (session.ls_base_url.as_deref(), session.csrf_token.as_deref()) {
            probe_ls_projects_rpc(base_url, csrf).await
        } else {
            (false, Vec::new())
        }
    };
    let local_fut = async {
        if let Some(ref paths) = session.local_discovery_paths {
            lokiro_runtime::project_discovery::discover_local_projects_with_options(paths, force_refresh).await
        } else {
            Vec::new()
        }
    };

    let ((ls_available, ls_projects), local_projects) = tokio::join!(ls_fut, local_fut);

    let mut projects: Vec<AntigravityProjectDescriptor> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for desc in ls_projects {
        merge_descriptor(&mut by_id, &mut projects, desc);
    }
    for info in local_projects {
        merge_descriptor(&mut by_id, &mut projects, to_project_descriptor(info));
    }

    if ls_available || !projects.is_empty() {
        enrich_projects_with_host_session(&mut projects, session);
    }

    let host_pid = session.host_project_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    projects.sort_by(|a, b| {
        let rank = |p: &AntigravityProjectDescriptor| -> u8 {
            if host_pid.is_some_and(|h| h == p.id) {
                0
            } else if !lokiro_runtime::is_codex_project_id(&p.id) {
                1
            } else if p.remote_host.is_none() {
                2
            } else {
                3
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    let result = (ls_available || !projects.is_empty(), projects);
    if !ttl.is_zero() {
        let mut guard = ls_project_discovery_cache().write().await;
        if guard.len() >= MAX_LS_PROJECT_DISCOVERY_CACHE_ENTRIES {
            guard.retain(|_, (ts, _)| ts.elapsed() < ttl);
            if guard.len() >= MAX_LS_PROJECT_DISCOVERY_CACHE_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(session.clone(), (std::time::Instant::now(), result.clone()));
    }
    result
}

pub(super) async fn create_antigravity_project_in_ls(session: &AntigravitySessionInfo, name: &str, normalized_root: &str) -> Option<AntigravityProjectDescriptor> {
    let (Some(base_url), Some(csrf)) = (session.ls_base_url.as_deref(), session.csrf_token.as_deref()) else { return None; };
    let clean_name = name.trim();
    let effective_name = if clean_name.is_empty() { default_workspace_name_from_path(normalized_root) } else { clean_name.to_string() };
    let body = json!({ "name": effective_name, "displayName": effective_name, "rootPath": normalized_root, "workspacePaths": [normalized_root] });
    match call_antigravity_ls_connect(base_url, csrf, "product.v1.ProjectService", "CreateProject", &body).await
    {
        Ok(val) => {
            let candidate = val.get("project").unwrap_or(&val);
            let mut desc = lokiro_runtime::antigravity::parse_projects_list_response(&json!([candidate])).into_iter().next().map(to_project_descriptor)?;
            if desc.workspace_paths.is_empty() { desc.workspace_paths.push(normalized_root.to_string()); }
            Some(desc)
        }
        Err(_) => None,
    }
}

pub(super) async fn list_workspaces(State(state): State<AppState>) -> ApiResult<Json<Vec<WorkspaceWithExecutionMode>>> {
    let list = state.store.list_workspaces().await?;
    let mut out = Vec::with_capacity(list.len());
    for ws in list {
        out.push(attach_workspace_execution_mode(&state, ws).await);
    }
    Ok(Json(out))
}

pub(super) async fn list_workspace_summaries(State(state): State<AppState>) -> ApiResult<Json<Vec<WorkspaceSummary>>> {
    Ok(Json(state.store.list_workspace_summaries().await?))
}

pub(super) async fn create_workspace(State(state): State<AppState>, Json(req): Json<CreateWorkspaceRequest>) -> ApiResult<(StatusCode, Json<WorkspaceWithExecutionMode>)> {
    if req.name.trim().is_empty() { return Err(LokiroError::Validation("workspace name must not be empty".into()).into()); }
    if req.root_path.trim().is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".into()).into()); }
    let normalized = resolve_local_workspace_root_path(&req.root_path);
    let target_key = workspace_path_key(&normalized);
    let clean_pid = normalize_antigravity_project_id(req.antigravity_project_id.as_deref());
    if let Some(existing) = find_workspace_by_path_key(&state.store, &target_key).await? {
        if req.resolve_existing {
            let final_ws = if existing.antigravity_project_id.is_none()
                && let Some(ref pid) = clean_pid
                && let Ok(updated) = state.store.set_workspace_antigravity_project_id(&existing.id, Some(pid)).await
            {
                updated
            } else {
                existing
            };
            if let Some(mode) = req.default_execution_mode {
                orchestrator::persist_workspace_execution_mode(&state, &final_ws.id, mode, Some("human_director")).await;
            }
            return Ok((StatusCode::OK, Json(attach_workspace_execution_mode(&state, final_ws).await)));
        }
        return Err(LokiroError::Conflict(format!("workspace already exists for root_path '{normalized}' (existing id '{}')", existing.id)).into());
    }
    let now = Utc::now();
    let ws = Workspace {
        id: Uuid::new_v4().to_string(), name: req.name.trim().to_string(), root_path: normalized, description: req.description,
        default_isolation: req.default_isolation.unwrap_or(IsolationMode::GitWorktree), default_run_mode: req.default_run_mode.unwrap_or_default(),
        antigravity_project_id: clean_pid, created_at: now, updated_at: now,
    };
    let created = state.store.create_workspace(ws).await?;
    let default_execution_mode = req.default_execution_mode.unwrap_or_default();
    if req.default_execution_mode.is_some() {
        orchestrator::persist_workspace_execution_mode(&state, &created.id, default_execution_mode, Some("human_director")).await;
    } else {
        state.set_workspace_execution_mode(&created.id, default_execution_mode).await;
    }
    Ok((StatusCode::CREATED, Json(WorkspaceWithExecutionMode { workspace: created, default_execution_mode })))
}

pub(super) async fn resolve_workspace(State(state): State<AppState>, Json(req): Json<ResolveWorkspaceRequest>) -> ApiResult<(StatusCode, Json<ResolveWorkspaceResponse>)> {
    if req.root_path.trim().is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".into()).into()); }
    let (workspace, created, normalized_root_path) = resolve_or_create_workspace_in_store(&state.store, &req.root_path, req.name.as_deref(), req.description.as_deref(), req.default_isolation, req.default_run_mode, req.antigravity_project_id.as_deref()).await?;
    if let Some(mode) = req.default_execution_mode {
        orchestrator::persist_workspace_execution_mode(&state, &workspace.id, mode, Some("human_director")).await;
    }
    let workspace = attach_workspace_execution_mode(&state, workspace).await;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(ResolveWorkspaceResponse { workspace, created, normalized_root_path })))
}

pub(super) async fn get_workspace(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<WorkspaceWithExecutionMode>> {
    let ws = state.store.get_workspace(&id).await?;
    Ok(Json(attach_workspace_execution_mode(&state, ws).await))
}

pub(super) async fn update_workspace(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<UpdateWorkspaceRequest>) -> ApiResult<Json<WorkspaceWithExecutionMode>> {
    let existing = state.store.get_workspace(&id).await?;
    let resolved_root = req.root_path.as_deref().map(resolve_local_workspace_root_path);
    let old_key = workspace_path_key(&resolve_local_workspace_root_path(&existing.root_path));
    let root_path_changed = resolved_root
        .as_deref()
        .filter(|s| !s.is_empty())
        .is_some_and(|next_root| workspace_path_key(next_root) != old_key);
    let next_antigravity_project_id = match req.antigravity_project_id {
        Some(explicit_opt) => Some(normalize_antigravity_project_id(explicit_opt.as_deref())),
        None if root_path_changed => match existing.antigravity_project_id.as_deref() {
            Some(existing_pid) if is_standalone_antigravity_project_id(existing_pid) => {
                if existing_pid == ANTIGRAVITY_STANDALONE_PROJECT_ID {
                    None
                } else {
                    Some(Some(ANTIGRAVITY_STANDALONE_PROJECT_ID.to_string()))
                }
            }
            Some(_) => Some(None),
            None => None,
        },
        None => None,
    };
    let updated = state.store.update_workspace(&id, WorkspaceUpdatePatch { name: req.name, root_path: resolved_root, description: req.description, default_isolation: req.default_isolation, default_run_mode: req.default_run_mode, antigravity_project_id: next_antigravity_project_id.clone() }).await?;
    if let Some(mode) = req.default_execution_mode {
        orchestrator::persist_workspace_execution_mode(&state, &id, mode, Some("human_director")).await;
    }
    if next_antigravity_project_id.is_some() {
        let session = resolve_antigravity_session_info(&state).await;
        invalidate_antigravity_projects_cache(Some(&session)).await;
    }
    Ok(Json(attach_workspace_execution_mode(&state, updated).await))
}

pub(super) async fn list_antigravity_projects(
    State(state): State<AppState>,
    Query(q): Query<AntigravityProjectsQuery>,
) -> ApiResult<Json<AntigravityProjectsResponse>> {
    let force_refresh = q.refresh.unwrap_or(false);
    let session = resolve_antigravity_session_info(&state).await;
    let ((available, projects), workspaces_res) = tokio::join!(
        discover_antigravity_projects_from_ls_with_options(&session, force_refresh),
        state.store.list_workspaces(),
    );
    let workspaces = workspaces_res?;
    let workspace_bindings = workspaces.iter().map(|ws| { evaluate_workspace_antigravity_binding(ws, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref()) }).collect();

    Ok(Json(AntigravityProjectsResponse { available, host_project_id: session.host_project_id, host_workspace_root: session.host_workspace_root, projects, workspace_bindings }))
}

pub(super) async fn resolve_workspace_antigravity_project(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, body: Option<Json<ResolveWorkspaceProjectRequest>>,
) -> ApiResult<Json<ResolveWorkspaceProjectResponse>> {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let force_refresh = req.refresh.unwrap_or(false);
    let session = resolve_antigravity_session_info(&state).await;
    let (ws, (ls_available, mut projects)) = tokio::try_join!(
        async { state.store.get_workspace(&id).await.map_err(ApiError::from) },
        async { Ok::<_, ApiError>(discover_antigravity_projects_from_ls_with_options(&session, force_refresh).await) },
    )?;

    // 1. Explicit bind / clear requested by caller.
    if let Some(explicit_opt) = req.antigravity_project_id {
        let clean = normalize_antigravity_project_id(explicit_opt.as_deref());
        let updated = state.store.set_workspace_antigravity_project_id(&id, clean.as_deref()).await?;
        invalidate_antigravity_projects_cache(Some(&session)).await;
        let binding = evaluate_workspace_antigravity_binding(&updated, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
        let (resolved, source, message) = if let Some(ref pid) = clean {
            if is_standalone_antigravity_project_id(pid) {
                (true, "standalone_binding".to_string(), Some(format!("Bound workspace '{}' to standalone Antigravity conversation mode ({}).", updated.name, ANTIGRAVITY_STANDALONE_PROJECT_ID)))
            } else if lokiro_runtime::is_codex_project_id(pid) {
                (true, "codex_explicit_binding".to_string(), Some(format!("Bound workspace '{}' to Codex project '{pid}'.", updated.name)))
            } else { (true, "explicit_binding".to_string(), Some(format!("Bound workspace '{}' to Antigravity project '{pid}'.", updated.name))) }
        } else { (false, "cleared".to_string(), Some(format!("Cleared Antigravity project binding on workspace '{}'.", updated.name))) };
        let workspace = attach_workspace_execution_mode(&state, updated).await;
        return Ok(Json(ResolveWorkspaceProjectResponse { workspace, binding, resolved, created_project: false, source, message }));
    }

    // 2. Auto-match against discovered Antigravity projects via strict exact canonical path key.
    let normalized_root = resolve_local_workspace_root_path(&ws.root_path);
    let ws_key = workspace_path_key(&normalized_root);
    if let Some(matched) = projects.iter().find(|p| {
        !lokiro_runtime::is_codex_project_id(&p.id)
            && p.workspace_paths.iter().any(|candidate| {
                let ckey = workspace_path_key(&normalize_antigravity_project_path(candidate));
                !ckey.is_empty() && ckey == ws_key
            })
    }) {
        let matched_id = matched.id.clone();
        let matched_name = matched.name.clone();
        let source = if matched.source.as_deref() == Some("antigravity_ls") {
            "ls_project_match".to_string()
        } else {
            "antigravity_local_match".to_string()
        };
        let updated = state.store.set_workspace_antigravity_project_id(&id, Some(&matched_id)).await?;
        let binding = evaluate_workspace_antigravity_binding(&updated, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
        let workspace = attach_workspace_execution_mode(&state, updated).await;
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace, binding, resolved: true, created_project: false, source, message: Some(format!("Matched and bound Antigravity project '{matched_name}' ({matched_id}) for '{normalized_root}'.")),
        }));
    }

    // 3. Optionally create a project in the local Antigravity Language Server.
    if req.create_if_missing.unwrap_or(true)
        && ls_available
        && let Some(created) =
            create_antigravity_project_in_ls(&session, &ws.name, &normalized_root).await
    {
        let created_id = created.id.clone();
        let created_name = created.name.clone();
        projects.push(created);
        let updated = state.store.set_workspace_antigravity_project_id(&id, Some(&created_id)).await?;
        invalidate_antigravity_projects_cache(Some(&session)).await;
        let binding = evaluate_workspace_antigravity_binding(&updated, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
        let workspace = attach_workspace_execution_mode(&state, updated).await;
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace, binding, resolved: true, created_project: true, source: "ls_project_created".to_string(), message: Some(format!("Created and bound Antigravity project '{created_name}' ({created_id}) for '{normalized_root}'.")),
        }));
    }

    // 4. Host session path matches target workspace path -> persist host_project_id.
    let host_matches = session.host_workspace_root.as_deref().map(workspace_path_key).is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk == ws_key);
    if host_matches && let Some(ref host_pid) = session.host_project_id {
        let updated = state.store.set_workspace_antigravity_project_id(&id, Some(host_pid)).await?;
        let binding = evaluate_workspace_antigravity_binding(&updated, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
        let workspace = attach_workspace_execution_mode(&state, updated).await;
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace, binding, resolved: true, created_project: false, source: "host_env_matched".to_string(), message: Some(format!("Workspace '{normalized_root}' matches active host Antigravity project '{host_pid}'.")),
        }));
    }

    // 4b. Auto-match against discovered local Codex projects via strict exact canonical path key.
    if let Some(matched) = projects.iter().find(|p| {
        lokiro_runtime::is_codex_project_id(&p.id)
            && p.remote_host.is_none()
            && p.workspace_paths.iter().any(|candidate| {
                let ckey = workspace_path_key(&normalize_antigravity_project_path(candidate));
                !ckey.is_empty() && ckey == ws_key
            })
    }) {
        let matched_id = matched.id.clone();
        let matched_name = matched.name.clone();
        let updated = state.store.set_workspace_antigravity_project_id(&id, Some(&matched_id)).await?;
        let binding = evaluate_workspace_antigravity_binding(&updated, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
        let workspace = attach_workspace_execution_mode(&state, updated).await;
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace,
            binding,
            resolved: true,
            created_project: false,
            source: "codex_project_match".to_string(),
            message: Some(format!("Matched and bound Codex project '{matched_name}' ({matched_id}) for '{normalized_root}' (Antigravity tasks run standalone if invoked).")),
        }));
    }

    // 5. Fallback for custom non-host local workspaces when LS does not register a project:
    //    bind standalone `outside-of-project` conversation mode so tasks omit `projectId` cleanly.
    if ls_available && req.create_if_missing.unwrap_or(true) && !host_matches {
        let updated = state.store.set_workspace_antigravity_project_id(&id, Some(ANTIGRAVITY_STANDALONE_PROJECT_ID)).await?;
        let binding = evaluate_workspace_antigravity_binding(&updated, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
        let workspace = attach_workspace_execution_mode(&state, updated).await;
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace, binding, resolved: true, created_project: false, source: "standalone_outside_project".to_string(),
            message: Some(format!("No separate Antigravity project exists for '{normalized_root}'; bound standalone conversation mode ({ANTIGRAVITY_STANDALONE_PROJECT_ID}) so tasks run isolated from the host project.")),
        }));
    }

    // 6. Unresolved: never silently bind mismatched host project!
    let binding = evaluate_workspace_antigravity_binding(&ws, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
    let msg = if !ls_available {
        format!(
            "No active Antigravity Language Server connection detected (ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN unset) to auto-discover a project for '{normalized_root}'. You can enter `antigravity_project_id` manually (or `{ANTIGRAVITY_STANDALONE_PROJECT_ID}`)."
        )
    } else { format!("No Antigravity project matched '{normalized_root}'. Open this folder in Antigravity, use standalone mode (`{ANTIGRAVITY_STANDALONE_PROJECT_ID}`), or bind `antigravity_project_id` manually.") };
    let workspace = attach_workspace_execution_mode(&state, ws).await;
    Ok(Json(ResolveWorkspaceProjectResponse { workspace, binding, resolved: false, created_project: false, source: "unresolved".to_string(), message: Some(msg) }))
}
