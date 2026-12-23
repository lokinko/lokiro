use super::*;

// =============================================================================
// Workspaces & Workspace-Grouped Multi-Task Sessions
// =============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct CreateWorkspaceRequest {
    name: String, root_path: String, description: Option<String>, default_isolation: Option<IsolationMode>,
    #[serde(default)] default_run_mode: Option<RunMode>,
    antigravity_project_id: Option<String>,
    #[serde(default)] resolve_existing: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct UpdateWorkspaceRequest {
    name: Option<String>, root_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")] description: Option<Option<String>>,
    default_isolation: Option<IsolationMode>,
    #[serde(default)] default_run_mode: Option<RunMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")] antigravity_project_id: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResolveWorkspaceRequest {
    root_path: String, name: Option<String>, description: Option<String>, default_isolation: Option<IsolationMode>,
    #[serde(default)] default_run_mode: Option<RunMode>,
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
    workspace: Workspace, binding: WorkspaceAntigravityBinding, resolved: bool, created_project: bool, source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ResolveWorkspaceResponse { workspace: Workspace, created: bool, normalized_root_path: String }

#[derive(Debug, Deserialize)]
pub(super) struct WorkspaceSessionsQuery { include_done: Option<bool>, limit_per_workspace: Option<usize>, refresh: Option<bool> }

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct WorkspaceTaskCounts { total: usize, active: usize, in_review: usize, done: usize, blocked: usize }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TaskSessionSummary {
    task: TaskNode,
    #[serde(default, skip_serializing_if = "Option::is_none")] conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] conversation_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] phase: Option<String>,
    #[serde(default)] active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] provider: Option<AgentProvider>,
    #[serde(default, skip_serializing_if = "Option::is_none")] transport: Option<AgentTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")] model: Option<String>,
    #[serde(default)] shared_conversation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] shared_parent_task_id: Option<String>,
    #[serde(default)] child_count: usize,
    #[serde(default)] pending_approvals: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")] latest_summary: Option<String>,
    last_activity_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkspaceSessionGroup {
    workspace: Workspace, normalized_root_path: String, task_counts: WorkspaceTaskCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")] active_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] host_antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] host_workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] project_binding_status: Option<WorkspaceProjectBindingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")] project_binding_warning: Option<String>,
    tasks: Vec<TaskSessionSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkspaceSessionsResponse { workspaces: Vec<WorkspaceSessionGroup> }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TaskSharedSessionInfo {
    scope_key: String, parent_task_id: String, conversation_id: String, provider: AgentProvider, transport: AgentTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")] model: Option<String>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TaskSessionDetailResponse {
    workspace: Workspace, task: TaskNode,
    #[serde(default, skip_serializing_if = "Option::is_none")] parent_task: Option<TaskNode>,
    child_tasks: Vec<TaskNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")] active_conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] shared_session: Option<TaskSharedSessionInfo>,
    channels: Vec<DiscussionChannel>, messages: Vec<DiscussionMessage>, events: Vec<AuditEvent>, pending_approvals: Vec<ApprovalRequest>,
}

#[derive(Debug, Deserialize)]
pub(super) struct PostTaskSessionMessageRequest { content: String, sender_name: Option<String>, channel_id: Option<String> }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PostTaskSessionMessageResponse { channel: DiscussionChannel, message: DiscussionMessage }

#[derive(Debug, Deserialize)]
pub(super) struct CreateTaskByPathRequest {
    pub(super) working_path: String,
    pub(super) workspace_name: Option<String>,
    pub(super) workspace_description: Option<String>,
    pub(super) default_isolation: Option<IsolationMode>,
    #[serde(default)] pub(super) default_run_mode: Option<RunMode>,
    pub(super) antigravity_project_id: Option<String>,
    #[serde(flatten)] pub(super) task: CreateTaskRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CreateTaskByPathResponse { pub(super) workspace: Workspace, pub(super) workspace_created: bool, pub(super) normalized_root_path: String, pub(super) task: TaskNode }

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

pub(super) async fn list_workspaces(State(state): State<AppState>) -> ApiResult<Json<Vec<Workspace>>> {
    Ok(Json(state.store.list_workspaces().await?))
}

pub(super) async fn list_workspace_summaries(State(state): State<AppState>) -> ApiResult<Json<Vec<WorkspaceSummary>>> {
    Ok(Json(state.store.list_workspace_summaries().await?))
}

pub(super) async fn create_workspace(State(state): State<AppState>, Json(req): Json<CreateWorkspaceRequest>) -> ApiResult<(StatusCode, Json<Workspace>)> {
    if req.name.trim().is_empty() { return Err(LokiroError::Validation("workspace name must not be empty".into()).into()); }
    if req.root_path.trim().is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".into()).into()); }
    let normalized = resolve_local_workspace_root_path(&req.root_path);
    let target_key = workspace_path_key(&normalized);
    let clean_pid = normalize_antigravity_project_id(req.antigravity_project_id.as_deref());
    if let Some(existing) = find_workspace_by_path_key(&state.store, &target_key).await? {
        if req.resolve_existing {
            if existing.antigravity_project_id.is_none()
                && let Some(ref pid) = clean_pid
                && let Ok(updated) = state.store.set_workspace_antigravity_project_id(&existing.id, Some(pid)).await
            { return Ok((StatusCode::OK, Json(updated))); }
            return Ok((StatusCode::OK, Json(existing)));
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
    Ok((StatusCode::CREATED, Json(created)))
}

pub(super) async fn resolve_workspace(State(state): State<AppState>, Json(req): Json<ResolveWorkspaceRequest>) -> ApiResult<(StatusCode, Json<ResolveWorkspaceResponse>)> {
    if req.root_path.trim().is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".into()).into()); }
    let (workspace, created, normalized_root_path) = resolve_or_create_workspace_in_store(&state.store, &req.root_path, req.name.as_deref(), req.description.as_deref(), req.default_isolation, req.default_run_mode, req.antigravity_project_id.as_deref()).await?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(ResolveWorkspaceResponse { workspace, created, normalized_root_path })))
}

pub(super) async fn get_workspace(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Workspace>> { Ok(Json(state.store.get_workspace(&id).await?)) }

pub(super) async fn update_workspace(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<UpdateWorkspaceRequest>) -> ApiResult<Json<Workspace>> {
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
    if next_antigravity_project_id.is_some() {
        let session = resolve_antigravity_session_info(&state).await;
        invalidate_antigravity_projects_cache(Some(&session)).await;
    }
    Ok(Json(updated))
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
        return Ok(Json(ResolveWorkspaceProjectResponse { workspace: updated, binding, resolved, created_project: false, source, message }));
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
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated, binding, resolved: true, created_project: false, source, message: Some(format!("Matched and bound Antigravity project '{matched_name}' ({matched_id}) for '{normalized_root}'.")),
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
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated, binding, resolved: true, created_project: true, source: "ls_project_created".to_string(), message: Some(format!("Created and bound Antigravity project '{created_name}' ({created_id}) for '{normalized_root}'.")),
        }));
    }

    // 4. Host session path matches target workspace path -> persist host_project_id.
    let host_matches = session.host_workspace_root.as_deref().map(workspace_path_key).is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk == ws_key);
    if host_matches && let Some(ref host_pid) = session.host_project_id {
        let updated = state.store.set_workspace_antigravity_project_id(&id, Some(host_pid)).await?;
        let binding = evaluate_workspace_antigravity_binding(&updated, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated, binding, resolved: true, created_project: false, source: "host_env_matched".to_string(), message: Some(format!("Workspace '{normalized_root}' matches active host Antigravity project '{host_pid}'.")),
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
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated,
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
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated, binding, resolved: true, created_project: false, source: "standalone_outside_project".to_string(),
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
    Ok(Json(ResolveWorkspaceProjectResponse { workspace: ws, binding, resolved: false, created_project: false, source: "unresolved".to_string(), message: Some(msg) }))
}

pub(super) fn parse_provider_field(val: &Value, key: &str) -> Option<AgentProvider> {
    read_nonempty_json_str(val, key).and_then(|s| s.parse::<AgentProvider>().ok())
}

pub(super) fn parse_transport_field(val: &Value, key: &str) -> Option<AgentTransport> {
    read_nonempty_json_str(val, key).and_then(|s| s.parse::<AgentTransport>().ok())
}

pub(super) async fn lookup_task_shared_session(store: &lokiro_store::Store, workspace_id: &str, runs: &[WorkflowRun], task: &TaskNode) -> Option<TaskSharedSessionInfo> {
    let mut scopes = Vec::new();
    for run in runs {
        if run.compiled_plan.included_task_ids.iter().any(|id| id == &task.id) {
            scopes.push(AppState::workspace_session_scope(workspace_id, Some(&run.id)));
            scopes.push(run.id.clone());
        }
    }
    scopes.push(AppState::workspace_session_scope(workspace_id, None));

    let mut parent_keys = Vec::new();
    if let Some(ref pid) = task.parent_task_id { parent_keys.push(pid.as_str()); }
    if let Some(group) = read_nonempty_json_str(&task.metadata, "shared_context_group")
        && !parent_keys.contains(&group.as_str())
    {
        // checked below
        for scope in &scopes {
            if let Ok(Some(rec)) = store.get_shared_session(scope, &group).await {
                return Some(TaskSharedSessionInfo { scope_key: rec.scope_key, parent_task_id: rec.parent_task_id, conversation_id: rec.conversation_id, provider: rec.provider, transport: rec.transport, model: rec.model, updated_at: rec.updated_at });
            }
        }
    }
    parent_keys.push(task.id.as_str());

    for scope in &scopes {
        for pkey in &parent_keys {
            if let Ok(Some(rec)) = store.get_shared_session(scope, pkey).await {
                return Some(TaskSharedSessionInfo { scope_key: rec.scope_key, parent_task_id: rec.parent_task_id, conversation_id: rec.conversation_id, provider: rec.provider, transport: rec.transport, model: rec.model, updated_at: rec.updated_at });
            }
        }
    }
    None
}

pub(super) fn is_task_channel(channel: &DiscussionChannel, task_id: &str) -> bool {
    if channel.participant_task_ids.iter().any(|id| id == task_id) { return true; }
    if channel.name == format!("task:{task_id}") { return true; }
    if channel.name.starts_with(&format!("handoff:{task_id}->"))
        || channel.name.ends_with(&format!("->{task_id}"))
    { return true; }
    false
}

pub(super) async fn list_workspace_sessions(State(state): State<AppState>, Query(q): Query<WorkspaceSessionsQuery>) -> ApiResult<Json<WorkspaceSessionsResponse>> {
    let include_done = q.include_done.unwrap_or(true);
    let force_refresh = q.refresh.unwrap_or(false);
    let session = resolve_antigravity_session_info(&state).await;
    let ((_ls_available, projects), workspaces_res) = tokio::join!(
        discover_antigravity_projects_from_ls_with_options(&session, force_refresh),
        state.store.list_workspaces(),
    );
    let workspaces = workspaces_res?;
    let mut groups_with_ts: Vec<(DateTime<Utc>, WorkspaceSessionGroup)> =
        Vec::with_capacity(workspaces.len());

    for ws in workspaces {
        let binding = evaluate_workspace_antigravity_binding(&ws, &projects, session.host_project_id.as_deref(), session.host_workspace_root.as_deref());
        let normalized_root_path = binding.normalized_root_path.clone();
        let (tasks, runs, pending_approvals, recent_events, active_jobs, worktree_conflicts) =
            tokio::try_join!(
                state.store.list_tasks(&ws.id, None),
                state.store.list_runs(&ws.id),
                state.store.list_approvals(&ws.id, Some(ApprovalStatus::Pending)),
                state.store.list_latest_timeline(&ws.id, None, None, None, Some(400)),
                async {
                    Ok(state
                        .store
                        .list_active_runtime_jobs_for_workspace(&ws.id)
                        .await
                        .unwrap_or_default())
                },
                async {
                    Ok(state
                        .store
                        .list_worktree_merge_conflicts(&ws.id, None)
                        .await
                        .unwrap_or_default())
                },
            )?;

        let active_run_id = runs.iter().filter(|r| matches!(r.status, RunStatus::Running | RunStatus::WaitingApproval)).max_by_key(|r| r.created_at).or_else(|| runs.iter().max_by_key(|r| r.created_at)).map(|r| r.id.clone());

        let mut child_counts: HashMap<String, usize> = HashMap::new();
        let mut parent_by_task: HashMap<String, String> = HashMap::new();
        for t in &tasks {
            if let Some(ref pid) = t.parent_task_id {
                parent_by_task.insert(t.id.clone(), pid.clone());
                if t.status != TaskStatus::Cancelled { *child_counts.entry(pid.clone()).or_insert(0) += 1; }
            }
        }

        let mut approvals_by_task: HashMap<&str, usize> = HashMap::new();
        for appr in &pending_approvals { if let Some(ref tid) = appr.task_id { *approvals_by_task.entry(tid.as_str()).or_insert(0) += 1; } }

        let mut events_by_task: HashMap<String, Vec<&AuditEvent>> = HashMap::new();
        for ev in &recent_events {
            if let Some(ref tid) = ev.task_id { events_by_task.entry(tid.clone()).or_default().push(ev); }
            if matches!(
                ev.event_type.as_str(),
                "worktree.merge_started"
                    | "worktree.merged"
                    | "worktree.merge_conflict"
                    | "worktree.conflict_party_responded"
                    | "worktree.merge_conflict_resolved"
                    | "worktree.merge_conflict_escalated"
                    | "worktree.merge_failed"
            ) {
                let parent_tid = read_nonempty_json_str(&ev.payload, "parent_task_id").or_else(|| { ev.task_id.as_deref().and_then(|tid| parent_by_task.get(tid).cloned()) });
                if let Some(pid) = parent_tid
                    && ev.task_id.as_deref() != Some(pid.as_str())
                { events_by_task.entry(pid).or_default().push(ev); }
            }
        }

        let mut conflicts_by_task: HashMap<String, Vec<&lokiro_store::WorktreeMergeConflictRecord>> =
            HashMap::new();
        for conflict in &worktree_conflicts {
            conflicts_by_task.entry(conflict.incoming_task_id.clone()).or_default().push(conflict);
            if let Some(pid) = parent_by_task.get(&conflict.incoming_task_id) { conflicts_by_task.entry(pid.clone()).or_default().push(conflict); }
        }

        let mut jobs_by_task: HashMap<&str, &lokiro_store::RuntimeJob> = HashMap::new();
        for job in &active_jobs {
            jobs_by_task.entry(job.task_id.as_str()).and_modify(|prev| { if job.updated_at > prev.updated_at { *prev = job; } }).or_insert(job);
        }

        let mut counts = WorkspaceTaskCounts::default();
        let mut summaries: Vec<TaskSessionSummary> = Vec::with_capacity(tasks.len());
        let mut ws_last_activity = ws.updated_at;

        for task in tasks {
            let child_count = child_counts.get(task.id.as_str()).copied().unwrap_or(0);
            let task_events = events_by_task.get(task.id.as_str()).map(Vec::as_slice).unwrap_or(&[]);
            let active_job = jobs_by_task.get(task.id.as_str()).copied();

            let mut conversation_id = active_job.and_then(|j| j.conversation_id.clone());
            let mut conversation_state: Option<String> = None;
            let mut phase: Option<String> = active_job.map(|j| {
                if let Some(p) = read_nonempty_json_str(&j.payload_json, "phase")
                    && matches!(p.as_str(), "decomposing" | "executing" | "merging" | "optimizing")
                { return p; }
                match j.job_kind {
                    lokiro_store::RuntimeJobKind::Decompose => "decomposing".to_string(),
                    lokiro_store::RuntimeJobKind::Step => { if child_count > 0 { "optimizing".to_string() } else { "executing".to_string() } }
                    lokiro_store::RuntimeJobKind::SharedGroup => "executing".to_string(),
                }
            });
            let mut active = active_job.is_some();
            let mut provider = active_job.and_then(|j| j.provider).or(task.preferred_provider);
            let mut transport = active_job.and_then(|j| j.transport);
            let mut model = active_job.and_then(|j| j.model.clone()).or_else(|| read_nonempty_json_str(&task.metadata, "model"));
            let mut shared_conversation =
                read_nonempty_json_str(&task.metadata, "shared_conversation_id").is_some()
                    || read_nonempty_json_str(&task.metadata, "parent_conversation_id").is_some();
            let mut shared_parent_task_id =
                read_nonempty_json_str(&task.metadata, "shared_context_group").or_else(|| task.parent_task_id.clone());
            let mut latest_summary = read_nonempty_json_str(&task.metadata, "decomposition_summary");
            let mut last_activity_at = task.updated_at;

            if let Some(job) = active_job
                && job.updated_at > last_activity_at
            { last_activity_at = job.updated_at; }

            for ev in task_events {
                if ev.created_at > last_activity_at { last_activity_at = ev.created_at; }
                let is_parent_mapped_merge = ev.task_id.as_deref() != Some(task.id.as_str())
                    && ev.event_type.starts_with("worktree.");
                if !is_parent_mapped_merge {
                    if let Some(cid) = read_nonempty_json_str(&ev.payload, "conversation_id") { conversation_id = Some(cid); }
                    if let Some(p) = parse_provider_field(&ev.payload, "provider") { provider = Some(p); }
                    if let Some(tr) = parse_transport_field(&ev.payload, "transport") { transport = Some(tr); }
                    if let Some(m) = read_nonempty_json_str(&ev.payload, "actual_model").or_else(|| read_nonempty_json_str(&ev.payload, "effective_model")).or_else(|| read_nonempty_json_str(&ev.payload, "model"))
                    { model = Some(m); }
                    if ev.payload.get("shared_conversation").and_then(Value::as_bool)
                        == Some(true)
                    { shared_conversation = true; }
                    if let Some(pid) = read_nonempty_json_str(&ev.payload, "shared_parent_task_id") { shared_parent_task_id = Some(pid); }
                }
                if let Some(s) = read_nonempty_json_str(&ev.payload, "summary").or_else(|| read_nonempty_json_str(&ev.payload, "handoff_summary")).or_else(|| read_nonempty_json_str(&ev.payload, "message")).or_else(|| read_nonempty_json_str(&ev.payload, "error"))
                { latest_summary = Some(s); }

                match ev.event_type.as_str() {
                    "task.decompose_dispatched" => {
                        phase = Some("decomposing".to_string());
                        active = true;
                        conversation_state = Some("starting".to_string());
                    }
                    "task.decompose_completed" => {
                        phase = Some("decomposing".to_string());
                        active = false;
                        conversation_state = Some("RUN_STATE_IDLE".to_string());
                    }
                    "task.decompose_failed" => {
                        phase = Some("decomposing".to_string());
                        active = false;
                        conversation_state = Some("failed".to_string());
                    }
                    "orchestrator.step_dispatched" => {
                        let ev_phase = read_nonempty_json_str(&ev.payload, "phase").filter(|p| { matches!(p.as_str(), "decomposing" | "executing" | "merging" | "optimizing") });
                        let is_rollup = read_nonempty_json_str(&ev.payload, "step_role").as_deref()
                            == Some("parent_rollup");
                        phase = Some(ev_phase.unwrap_or_else(|| { if is_rollup { "optimizing".to_string() } else { "executing".to_string() } }));
                        active = true;
                        conversation_state = Some("starting".to_string());
                    }
                    "task.claimed" => {
                        if phase.as_deref() != Some("optimizing") {
                            let ev_phase = read_nonempty_json_str(&ev.payload, "phase").filter(|p| { matches!(p.as_str(), "decomposing" | "executing" | "merging" | "optimizing") });
                            phase = Some(ev_phase.unwrap_or_else(|| "executing".to_string()));
                        }
                        active = true;
                        conversation_state = Some("starting".to_string());
                    }
                    "task.conversation_state" | "agent.conversation_state" => {
                        if let Some(ev_phase) = read_nonempty_json_str(&ev.payload, "phase")
                            && matches!(ev_phase.as_str(), "decomposing" | "executing" | "merging" | "optimizing")
                        { phase = Some(ev_phase); }
                        if let Some(st) = read_nonempty_json_str(&ev.payload, "run_state").or_else(|| read_nonempty_json_str(&ev.payload, "state"))
                        { active = st == "RUN_STATE_RUNNING" || st == "starting"; conversation_state = Some(st); }
                    }
                    "worktree.merge_started" => {
                        phase = Some("merging".to_string());
                        active = true;
                        conversation_state = Some("RUN_STATE_RUNNING".to_string());
                        if let (Some(branch), Some(target)) = (
                            read_nonempty_json_str(&ev.payload, "branch"), read_nonempty_json_str(&ev.payload, "target_branch"),
                        ) {
                            latest_summary = Some(format!("Merging {branch} -> {target}"));
                        }
                    }
                    "worktree.merge_conflict" | "worktree.conflict_party_responded" => {
                        phase = Some("merging".to_string());
                        active = true;
                        conversation_state = Some("RUN_STATE_RUNNING".to_string());
                    }
                    "worktree.merge_conflict_escalated" | "worktree.merge_failed" => {
                        phase = Some("merging".to_string());
                        active = false;
                        conversation_state = Some("failed".to_string());
                    }
                    "worktree.merge_conflict_resolved" | "worktree.merged" => {
                        phase = Some("merging".to_string());
                        active = false;
                        conversation_state = Some("RUN_STATE_IDLE".to_string());
                        if ev.event_type == "worktree.merged"
                            && let (Some(branch), Some(target)) = (read_nonempty_json_str(&ev.payload, "branch"), read_nonempty_json_str(&ev.payload, "target_branch"))
                        { latest_summary = Some(format!("Merged {branch} -> {target}")); }
                    }
                    "task.handoff" | "task.released" | "task.completed" => {
                        active = false;
                        conversation_state = Some("RUN_STATE_IDLE".to_string());
                    }
                    "task.failed" => { active = false; conversation_state = Some("failed".to_string()); }
                    _ => {}
                }
            }

            if let Some(task_conflicts) = conflicts_by_task.get(task.id.as_str())
                && !matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled)
                && !(active && phase.as_deref() == Some("optimizing"))
            {
                if task_conflicts.iter().any(|c| c.status == lokiro_store::WorktreeConflictStatus::Resolving)
                {
                    phase = Some("merging".to_string());
                    active = true;
                    conversation_state = Some("RUN_STATE_RUNNING".to_string());
                } else if task_conflicts.iter().any(|c| {
                    matches!(c.status, lokiro_store::WorktreeConflictStatus::Escalated | lokiro_store::WorktreeConflictStatus::Failed)
                }) {
                    phase = Some("merging".to_string());
                    active = false;
                    conversation_state = Some("failed".to_string());
                }
            }

            if conversation_id.is_none() {
                conversation_id = read_nonempty_json_str(&task.metadata, "shared_conversation_id").or_else(|| read_nonempty_json_str(&task.metadata, "parent_conversation_id")).or_else(|| read_nonempty_json_str(&task.metadata, "decomposition_conversation_id"));
            }
            if provider.is_none() { provider = parse_provider_field(&task.metadata, "shared_conversation_provider"); }
            if transport.is_none() { transport = parse_transport_field(&task.metadata, "shared_conversation_transport"); }

            // Reconcile active flag with authoritative task status.
            if matches!(task.status, TaskStatus::Claimed | TaskStatus::Running) {
                active = true;
                if phase.is_none() || phase.as_deref() == Some("merging") {
                    phase = Some(if child_count > 0 { "optimizing".to_string() } else { "executing".to_string() });
                }
                if conversation_state.is_none() { conversation_state = Some("RUN_STATE_RUNNING".to_string()); }
            } else if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed) {
                active = false;
                if task.status == TaskStatus::Failed {
                    conversation_state = Some("failed".to_string());
                } else if task.status == TaskStatus::Cancelled {
                    conversation_state = Some("RUN_STATE_CANCELLING".to_string());
                } else if conversation_state.is_some() { conversation_state = Some("RUN_STATE_IDLE".to_string()); }
            } else if active_job.is_none()
                && matches!(phase.as_deref(), Some("executing" | "optimizing"))
            {
                active = false;
                if conversation_state.as_deref() == Some("RUN_STATE_RUNNING")
                    || conversation_state.as_deref() == Some("starting")
                { conversation_state = Some("RUN_STATE_IDLE".to_string()); }
            }

            if last_activity_at > ws_last_activity { ws_last_activity = last_activity_at; }

            counts.total += 1;
            if active || matches!(task.status, TaskStatus::Claimed | TaskStatus::Running) { counts.active += 1; }
            if task.status == TaskStatus::InReview { counts.in_review += 1; }
            if task.status == TaskStatus::Done { counts.done += 1; }
            if task.status == TaskStatus::Blocked { counts.blocked += 1; }

            if !include_done && matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) { continue; }

            let pending_count = approvals_by_task.get(task.id.as_str()).copied().unwrap_or(0);

            summaries.push(TaskSessionSummary {
                task, conversation_id, conversation_state, phase, active, provider, transport, model, shared_conversation, shared_parent_task_id, child_count, pending_approvals: pending_count, latest_summary, last_activity_at,
            });
        }

        summaries.sort_by(|a, b| { b.active.cmp(&a.active).then_with(|| b.last_activity_at.cmp(&a.last_activity_at)).then_with(|| b.task.priority.cmp(&a.task.priority)) });
        if let Some(limit) = q.limit_per_workspace { summaries.truncate(limit); }

        groups_with_ts.push((
            ws_last_activity,
            WorkspaceSessionGroup {
                workspace: ws, normalized_root_path, task_counts: counts, active_run_id, antigravity_project_id: binding.antigravity_project_id,
                host_antigravity_project_id: binding.host_antigravity_project_id, host_workspace_root: binding.host_workspace_root, project_binding_status: Some(binding.status), project_binding_warning: binding.warning, tasks: summaries,
            },
        ));
    }

    groups_with_ts.sort_by_key(|a| std::cmp::Reverse(a.0));
    let groups = groups_with_ts.into_iter().map(|(_, g)| g).collect();
    Ok(Json(WorkspaceSessionsResponse { workspaces: groups }))
}

pub(super) async fn get_task_session(State(state): State<AppState>, AxumPath(task_id): AxumPath<String>) -> ApiResult<Json<TaskSessionDetailResponse>> {
    let task = state.store.get_task(&task_id).await?;
    let ws_id = task.workspace_id.as_str();
    let (workspace, all_tasks, runs, events, active_jobs, all_channels, all_pending_approvals) =
        tokio::try_join!(
            state.store.get_workspace(ws_id),
            state.store.list_tasks(ws_id, None),
            state.store.list_runs(ws_id),
            state.store.list_latest_task_timeline(ws_id, &task.id, Some(400)),
            async {
                Ok(state
                    .store
                    .list_active_runtime_jobs_for_workspace(ws_id)
                    .await
                    .unwrap_or_default())
            },
            state.store.list_channels(ws_id, None),
            state.store.list_approvals(ws_id, Some(ApprovalStatus::Pending)),
        )?;

    let parent_task = task.parent_task_id.as_deref().and_then(|pid| all_tasks.iter().find(|t| t.id == pid).cloned());
    let child_tasks: Vec<TaskNode> = all_tasks.iter().filter(|t| { t.parent_task_id.as_deref() == Some(task.id.as_str()) && t.status != TaskStatus::Cancelled }).cloned().collect();
    let channels: Vec<DiscussionChannel> = all_channels.into_iter().filter(|ch| is_task_channel(ch, &task.id)).collect();

    let (shared_session, messages_res) = tokio::join!(
        lookup_task_shared_session(&state.store, &workspace.id, &runs, &task),
        async {
            let mut collected = Vec::new();
            for ch in &channels {
                let mut ch_msgs = state.store.list_discussion_messages(&ch.id, None, Some(200)).await?;
                collected.append(&mut ch_msgs);
            }
            Ok::<_, LokiroError>(collected)
        },
    );
    let mut messages = messages_res?;
    messages.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));

    let active_conversation_id = active_jobs.iter().filter(|j| j.task_id == task.id).max_by_key(|j| j.updated_at).and_then(|j| j.conversation_id.clone()).or_else(|| {
            events.iter().rev().find_map(|ev| read_nonempty_json_str(&ev.payload, "conversation_id"))
        }).or_else(|| shared_session.as_ref().map(|s| s.conversation_id.clone())).or_else(|| read_nonempty_json_str(&task.metadata, "shared_conversation_id")).or_else(|| read_nonempty_json_str(&task.metadata, "parent_conversation_id")).or_else(|| read_nonempty_json_str(&task.metadata, "decomposition_conversation_id"));

    let pending_approvals: Vec<ApprovalRequest> = all_pending_approvals.into_iter().filter(|a| a.task_id.as_deref() == Some(task.id.as_str())).collect();

    Ok(Json(TaskSessionDetailResponse { workspace, task, parent_task, child_tasks, active_conversation_id, shared_session, channels, messages, events, pending_approvals }))
}

pub(super) async fn post_task_session_message(
    State(state): State<AppState>, AxumPath(task_id): AxumPath<String>, Json(req): Json<PostTaskSessionMessageRequest>,
) -> ApiResult<(StatusCode, Json<PostTaskSessionMessageResponse>)> {
    if req.content.trim().is_empty() { return Err(LokiroError::Validation("message content must not be empty".into()).into()); }
    let task = state.store.get_task(&task_id).await?;
    let sender_name = req.sender_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Human Director").to_string();

    let channel = if let Some(ref ch_id) = req.channel_id {
        let ch = state.store.get_channel(ch_id).await?;
        if ch.workspace_id != task.workspace_id {
            return Err(LokiroError::PolicyViolation(format!("channel '{}' belongs to workspace '{}', not task workspace '{}'", ch.id, ch.workspace_id, task.workspace_id)).into());
        }
        ch
    } else {
        let all_channels = state.store.list_channels(&task.workspace_id, None).await?;
        let canonical_name = format!("task:{}", task.id);
        if let Some(existing) = all_channels.iter().find(|c| c.name == canonical_name).or_else(|| { all_channels.iter().find(|c| c.participant_task_ids.iter().any(|id| id == &task.id)) }).cloned()
        { existing } else {
            let new_channel = DiscussionChannel {
                id: Uuid::new_v4().to_string(), workspace_id: task.workspace_id.clone(), run_id: None, name: canonical_name,
                topic: format!("Session channel for task '{}'", task.title), participant_task_ids: vec![task.id.clone()], message_budget: 100, created_at: Utc::now(),
            };
            state.store.create_channel(new_channel).await?
        }
    };

    let sender_id = format!("human:{sender_name}");
    let (message, _) = state.store.post_discussion_message(&channel.id, &sender_id, &sender_name, SenderType::HumanDirector, Some(&task.id), req.content.trim(), None).await?;

    Ok((StatusCode::CREATED, Json(PostTaskSessionMessageResponse { channel, message })))
}
