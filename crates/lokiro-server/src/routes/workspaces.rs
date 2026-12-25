use super::*;

// =============================================================================
// Workspaces & Antigravity Project Binding
// =============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct CreateWorkspaceRequest {
    name: String, root_path: String, description: Option<String>, default_isolation: Option<IsolationMode>,
    #[serde(default)] default_run_mode: Option<RunMode>,
    #[serde(default, alias = "execution_mode")] default_execution_mode: Option<ExecutionMode>,
    antigravity_project_id: Option<String>, #[serde(default)] resolve_existing: bool,
}
#[derive(Debug, Deserialize)]
pub(super) struct UpdateWorkspaceRequest {
    name: Option<String>, root_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")] description: Option<Option<String>>,
    default_isolation: Option<IsolationMode>, #[serde(default)] default_run_mode: Option<RunMode>,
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
#[derive(Debug, Default, Deserialize)]
pub(super) struct ResolveWorkspaceProjectRequest {
    #[serde(default, deserialize_with = "deserialize_double_option")] antigravity_project_id: Option<Option<String>>,
    create_if_missing: Option<bool>, refresh: Option<bool>,
}
#[derive(Debug, Serialize)]
pub(super) struct AntigravityProjectsResponse {
    available: bool, #[serde(skip_serializing_if = "Option::is_none")] host_project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] host_workspace_root: Option<String>,
    projects: Vec<AntigravityProjectDescriptor>, workspace_bindings: Vec<WorkspaceAntigravityBinding>,
}
#[derive(Debug, Serialize)]
pub(super) struct ResolveWorkspaceProjectResponse {
    workspace: Workspace, binding: WorkspaceAntigravityBinding, resolved: bool, created_project: bool, source: String,
    #[serde(skip_serializing_if = "Option::is_none")] message: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ResolveWorkspaceResponse { workspace: Workspace, created: bool, normalized_root_path: String }

#[derive(Debug, Serialize)]
pub(super) struct BindingSummaryFields {
    #[serde(skip_serializing_if = "Option::is_none")] antigravity_project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] host_antigravity_project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] host_workspace_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] project_binding_status: Option<WorkspaceProjectBindingStatus>,
    #[serde(skip_serializing_if = "Option::is_none")] project_binding_warning: Option<String>,
}
impl BindingSummaryFields {
    pub(super) fn from_binding(b: Option<&WorkspaceAntigravityBinding>, session: Option<&AntigravitySessionInfo>) -> Self {
        Self {
            antigravity_project_id: b.and_then(|x| x.antigravity_project_id.clone()),
            host_antigravity_project_id: b.and_then(|x| x.host_antigravity_project_id.clone()).or_else(|| session.and_then(|s| s.host_project_id.clone())),
            host_workspace_root: b.and_then(|x| x.host_workspace_root.clone()).or_else(|| session.and_then(|s| s.host_workspace_root.clone())),
            project_binding_status: b.map(|x| x.status), project_binding_warning: b.and_then(|x| x.warning.clone()),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateTaskByPathRequest {
    pub(super) working_path: String, pub(super) workspace_name: Option<String>, pub(super) workspace_description: Option<String>,
    pub(super) default_isolation: Option<IsolationMode>, #[serde(default)] pub(super) default_run_mode: Option<RunMode>,
    #[serde(default, alias = "execution_mode")] pub(super) default_execution_mode: Option<ExecutionMode>,
    pub(super) antigravity_project_id: Option<String>, #[serde(flatten)] pub(super) task: CreateTaskRequest,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CreateTaskByPathResponse { pub(super) workspace: Workspace, pub(super) workspace_created: bool, pub(super) normalized_root_path: String, pub(super) task: TaskNode }

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AntigravitySessionInfo {
    pub(crate) ls_base_url: Option<String>, pub(crate) csrf_token: Option<String>,
    pub(crate) host_project_id: Option<String>, pub(crate) host_workspace_root: Option<String>,
    pub(crate) local_discovery_paths: Option<lokiro_runtime::LocalProjectDiscoveryPaths>,
}
impl AntigravitySessionInfo {
    pub(super) fn eval_binding(&self, ws: &Workspace, projects: &[AntigravityProjectDescriptor]) -> WorkspaceAntigravityBinding {
        evaluate_workspace_antigravity_binding(ws, projects, self.host_project_id.as_deref(), self.host_workspace_root.as_deref())
    }
}

const MAX_LS_PROJECT_DISCOVERY_CACHE_ENTRIES: usize = 64;
type LsDiscoveryCacheValue = (std::time::Instant, (bool, Vec<AntigravityProjectDescriptor>));

fn ls_project_discovery_cache() -> &'static tokio::sync::RwLock<HashMap<AntigravitySessionInfo, LsDiscoveryCacheValue>> {
    static CACHE: std::sync::OnceLock<tokio::sync::RwLock<HashMap<AntigravitySessionInfo, LsDiscoveryCacheValue>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(tokio::sync::RwLock::default)
}
async fn invalidate_antigravity_projects_cache(session: Option<&AntigravitySessionInfo>) {
    { let mut g = ls_project_discovery_cache().write().await; if let Some(k) = session { g.remove(k); } else { g.clear(); } }
    lokiro_runtime::project_discovery::invalidate_local_project_discovery_cache(session.and_then(|s| s.local_discovery_paths.as_ref())).await;
}
fn normalize_ls_base_url(raw: &str) -> Option<String> {
    let t = raw.trim().trim_end_matches('/');
    (!t.is_empty()).then(|| if t.starts_with("http://") || t.starts_with("https://") { t.to_string() } else { format!("http://{t}") })
}

pub(crate) async fn resolve_antigravity_session_info(state: &AppState) -> AntigravitySessionInfo {
    if let Some(ov) = state.antigravity_session_override.read().await.clone() {
        return AntigravitySessionInfo {
            ls_base_url: ov.ls_base_url.as_deref().and_then(normalize_ls_base_url),
            csrf_token: trim_opt(ov.csrf_token), host_project_id: trim_opt(ov.host_project_id),
            host_workspace_root: ov.host_workspace_root.as_deref().map(resolve_local_workspace_root_path).filter(|s| !s.is_empty()),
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
        csrf_token: trim_opt(std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok()),
        host_project_id: host_antigravity_project_id(), host_workspace_root: resolve_host_workspace_root(),
        local_discovery_paths: Some(lokiro_runtime::LocalProjectDiscoveryPaths::detect_from_env()),
    }
}

async fn call_antigravity_ls_connect(base_url: &str, csrf: &str, service: &str, method: &str, body: &Value) -> Result<Value, (Option<reqwest::StatusCode>, String)> {
    let resp = lokiro_runtime::local_http_client().post(format!("{base_url}/{service}/{method}"))
        .header("Content-Type", "application/json").header("Connect-Protocol-Version", "1").header("x-antigravity-csrf-token", csrf)
        .json(body).send().await.map_err(|e| (None, e.to_string()))?;
    let (status, text) = (resp.status(), resp.text().await.unwrap_or_default());
    if !status.is_success() { return Err((Some(status), text)); }
    serde_json::from_str(&text).map_err(|e| (Some(status), e.to_string()))
}
fn to_project_descriptor(p: lokiro_runtime::AntigravityProjectInfo) -> AntigravityProjectDescriptor {
    AntigravityProjectDescriptor { id: p.id, name: p.name, workspace_paths: p.workspace_paths, provider: p.provider, source: p.source, remote_host: p.remote_host }
}
fn push_unique_path(paths: &mut Vec<String>, path: String) {
    let key = workspace_path_key(&normalize_antigravity_project_path(&path));
    if !key.is_empty() && !project_matches_path_key(paths, &key) { paths.push(path); }
}

fn enrich_projects_with_host_session(projects: &mut Vec<AntigravityProjectDescriptor>, session: &AntigravitySessionInfo) {
    let Some(host_pid) = trim_opt_str(session.host_project_id.as_deref()).filter(|s| !is_standalone_antigravity_project_id(s)) else { return; };
    let host_root = session.host_workspace_root.as_deref().map(normalize_antigravity_project_path).filter(|s| !s.is_empty());
    if let Some(existing) = projects.iter_mut().find(|p| p.id == host_pid) {
        let had_paths = !existing.workspace_paths.is_empty();
        if let Some(ref root) = host_root {
            push_unique_path(&mut existing.workspace_paths, root.clone());
            if existing.name == existing.id || !had_paths { existing.name = default_workspace_name_from_path(root); }
        }
        if existing.provider.is_none() { existing.provider = Some("antigravity".to_string()); }
    } else if let Some(root) = host_root {
        projects.push(AntigravityProjectDescriptor {
            id: host_pid.to_string(), name: default_workspace_name_from_path(&root), workspace_paths: vec![root],
            provider: Some("antigravity".to_string()), source: Some("host_env".to_string()), remote_host: None,
        });
    }
}

fn merge_descriptor(by_id: &mut HashMap<String, usize>, projects: &mut Vec<AntigravityProjectDescriptor>, incoming: AntigravityProjectDescriptor) {
    let Some(&idx) = by_id.get(&incoming.id) else { by_id.insert(incoming.id.clone(), projects.len()); projects.push(incoming); return; };
    let existing = &mut projects[idx];
    if (existing.name == existing.id || (existing.workspace_paths.is_empty() && !incoming.workspace_paths.is_empty()))
        && !incoming.name.is_empty() && incoming.name != incoming.id
    { existing.name = incoming.name; }
    if existing.provider.is_none() { existing.provider = incoming.provider; }
    if let Some(src) = incoming.source
        && (existing.source.is_none() || (existing.source.as_deref() == Some("antigravity_ls") && src == "antigravity_config"))
    { existing.source = Some(src); }
    if existing.remote_host.is_none() { existing.remote_host = incoming.remote_host; }
    for path in incoming.workspace_paths { push_unique_path(&mut existing.workspace_paths, path); }
}

async fn probe_ls_projects_rpc(base_url: &str, csrf: &str) -> (bool, Vec<AntigravityProjectDescriptor>) {
    let (mut ls_available, mut parsed) = (false, Vec::new());
    for (svc, method, body, from_convs) in [
        ("product.v1.ProjectService", "ListProjects", json!({}), false),
        ("product.v1.ConversationService", "ListProjects", json!({}), false),
        ("product.v1.ConversationService", "ListConversations", json!({ "pageSize": 100 }), true),
    ] {
        match call_antigravity_ls_connect(base_url, csrf, svc, method, &body).await {
            Ok(val) => {
                ls_available = true;
                parsed = if from_convs {
                    lokiro_runtime::antigravity::parse_projects_from_conversations_response(&val).into_iter()
                        .filter(|p| !is_standalone_antigravity_project_id(&p.id)).map(to_project_descriptor).collect()
                } else { lokiro_runtime::antigravity::parse_projects_list_response(&val).into_iter().map(to_project_descriptor).collect() };
                break;
            }
            Err((Some(st), b)) if lokiro_runtime::antigravity::is_connect_unimplemented_error(st, &b) => if from_convs { ls_available = true; },
            Err((None, _)) => break,
            Err(_) => { ls_available = true; break; }
        }
    }
    (ls_available, parsed)
}

pub(super) async fn discover_antigravity_projects_from_ls_with_options(session: &AntigravitySessionInfo, force_refresh: bool) -> (bool, Vec<AntigravityProjectDescriptor>) {
    let ttl = lokiro_runtime::project_discovery::local_project_discovery_cache_ttl();
    if !force_refresh && !ttl.is_zero() {
        let guard = ls_project_discovery_cache().read().await;
        if let Some((ts, cached)) = guard.get(session) && ts.elapsed() < ttl { return cached.clone(); }
    }
    let ((ls_available, ls_projects), local_projects) = tokio::join!(
        async { if let (Some(u), Some(c)) = (session.ls_base_url.as_deref(), session.csrf_token.as_deref()) { probe_ls_projects_rpc(u, c).await } else { (false, Vec::new()) } },
        async { if let Some(ref p) = session.local_discovery_paths { lokiro_runtime::project_discovery::discover_local_projects_with_options(p, force_refresh).await } else { Vec::new() } },
    );
    let (mut projects, mut by_id) = (Vec::new(), HashMap::new());
    for desc in ls_projects.into_iter().chain(local_projects.into_iter().map(to_project_descriptor)) { merge_descriptor(&mut by_id, &mut projects, desc); }
    if ls_available || !projects.is_empty() { enrich_projects_with_host_session(&mut projects, session); }
    let host_pid = trim_opt_str(session.host_project_id.as_deref());
    projects.sort_by(|a, b| {
        let rank = |p: &AntigravityProjectDescriptor| -> u8 {
            if host_pid.is_some_and(|h| h == p.id) { 0 } else if !lokiro_runtime::is_codex_project_id(&p.id) { 1 }
            else if p.remote_host.is_none() { 2 } else { 3 }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    let result = (ls_available || !projects.is_empty(), projects);
    if !ttl.is_zero() {
        let mut guard = ls_project_discovery_cache().write().await;
        if guard.len() >= MAX_LS_PROJECT_DISCOVERY_CACHE_ENTRIES {
            guard.retain(|_, (ts, _)| ts.elapsed() < ttl);
            if guard.len() >= MAX_LS_PROJECT_DISCOVERY_CACHE_ENTRIES { guard.clear(); }
        }
        guard.insert(session.clone(), (std::time::Instant::now(), result.clone()));
    }
    result
}

async fn create_antigravity_project_in_ls(session: &AntigravitySessionInfo, name: &str, normalized_root: &str) -> Option<AntigravityProjectDescriptor> {
    let (Some(u), Some(c)) = (session.ls_base_url.as_deref(), session.csrf_token.as_deref()) else { return None; };
    let effective = trim_opt_str(Some(name)).map_or_else(|| default_workspace_name_from_path(normalized_root), ToString::to_string);
    let body = json!({ "name": effective, "displayName": effective, "rootPath": normalized_root, "workspacePaths": [normalized_root] });
    let val = call_antigravity_ls_connect(u, c, "product.v1.ProjectService", "CreateProject", &body).await.ok()?;
    let mut desc = lokiro_runtime::antigravity::parse_projects_list_response(&json!([val.get("project").unwrap_or(&val)])).into_iter().next().map(to_project_descriptor)?;
    if desc.workspace_paths.is_empty() { desc.workspace_paths.push(normalized_root.to_string()); }
    Some(desc)
}

async fn load_session_projects_and_workspaces(state: &AppState, refresh: bool) -> ApiResult<(AntigravitySessionInfo, bool, Vec<AntigravityProjectDescriptor>, Vec<Workspace>)> {
    let session = resolve_antigravity_session_info(state).await;
    let ((available, projects), workspaces) = tokio::join!(discover_antigravity_projects_from_ls_with_options(&session, refresh), state.store.list_workspaces());
    Ok((session, available, projects, workspaces?))
}

pub(super) async fn list_workspaces(State(s): State<AppState>) -> ApiResult<Json<Vec<Workspace>>> {
    let list = s.store.list_workspaces().await?;
    for ws in &list { s.set_workspace_execution_mode(&ws.id, ws.default_execution_mode).await; }
    Ok(Json(list))
}
pub(super) async fn list_workspace_summaries(State(s): State<AppState>) -> ApiResult<Json<Vec<WorkspaceSummary>>> { Ok(Json(s.store.list_workspace_summaries().await?)) }
pub(super) async fn get_workspace(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Workspace>> {
    let ws = s.store.get_workspace(&id).await?;
    s.set_workspace_execution_mode(&ws.id, ws.default_execution_mode).await;
    Ok(Json(ws))
}

pub(super) async fn create_workspace(State(s): State<AppState>, Json(req): Json<CreateWorkspaceRequest>) -> ApiResult<(StatusCode, Json<Workspace>)> {
    let name = require_nonempty(&req.name, "workspace name must not be empty")?.to_string();
    require_nonempty(&req.root_path, "workspace root_path must not be empty")?;
    let (normalized, clean_pid) = (resolve_local_workspace_root_path(&req.root_path), normalize_antigravity_project_id(req.antigravity_project_id.as_deref()));
    if let Some(existing) = find_workspace_by_path_key(&s.store, &workspace_path_key(&normalized)).await? {
        if !req.resolve_existing { return Err(LokiroError::Conflict(format!("workspace already exists for root_path '{normalized}' (existing id '{}')", existing.id)).into()); }
        let mut final_ws = if existing.antigravity_project_id.is_none()
            && let Some(ref pid) = clean_pid
            && let Ok(updated) = s.store.set_workspace_antigravity_project_id(&existing.id, Some(pid)).await
        { updated } else { existing };
        if let Some(mode) = req.default_execution_mode
            && let Some(updated) = orchestrator::persist_workspace_execution_mode(&s, &final_ws.id, mode, Some("human_director")).await
        {
            final_ws = updated;
        } else {
            s.set_workspace_execution_mode(&final_ws.id, final_ws.default_execution_mode).await;
        }
        return Ok((StatusCode::OK, Json(final_ws)));
    }
    let now = Utc::now();
    let default_execution_mode = req.default_execution_mode.unwrap_or_default();
    let ws = Workspace {
        id: Uuid::new_v4().to_string(), name, root_path: normalized, description: req.description,
        default_isolation: req.default_isolation.unwrap_or(IsolationMode::GitWorktree),
        default_run_mode: req.default_run_mode.unwrap_or_default(), default_execution_mode,
        antigravity_project_id: clean_pid, created_at: now, updated_at: now,
    };
    let created = s.store.create_workspace(ws).await?;
    s.set_workspace_execution_mode(&created.id, created.default_execution_mode).await;
    Ok((StatusCode::CREATED, Json(created)))
}

pub(super) async fn resolve_workspace(State(s): State<AppState>, Json(req): Json<ResolveWorkspaceRequest>) -> ApiResult<(StatusCode, Json<ResolveWorkspaceResponse>)> {
    require_nonempty(&req.root_path, "workspace root_path must not be empty")?;
    let (mut workspace, created, normalized_root_path) = resolve_or_create_workspace_in_store(
        &s.store, &req.root_path, req.name.as_deref(), req.description.as_deref(),
        req.default_isolation, req.default_run_mode, req.antigravity_project_id.as_deref(),
    ).await?;
    if let Some(mode) = req.default_execution_mode
        && let Some(updated) = orchestrator::persist_workspace_execution_mode(&s, &workspace.id, mode, Some("human_director")).await
    {
        workspace = updated;
    } else {
        s.set_workspace_execution_mode(&workspace.id, workspace.default_execution_mode).await;
    }
    Ok((if created { StatusCode::CREATED } else { StatusCode::OK }, Json(ResolveWorkspaceResponse { workspace, created, normalized_root_path })))
}

pub(super) async fn update_workspace(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<UpdateWorkspaceRequest>) -> ApiResult<Json<Workspace>> {
    let existing = s.store.get_workspace(&id).await?;
    let resolved_root = req.root_path.as_deref().map(resolve_local_workspace_root_path);
    let old_key = workspace_path_key(&resolve_local_workspace_root_path(&existing.root_path));
    let root_changed = resolved_root.as_deref().filter(|r| !r.is_empty()).is_some_and(|r| workspace_path_key(r) != old_key);
    let next_pid = match req.antigravity_project_id {
        Some(explicit) => Some(normalize_antigravity_project_id(explicit.as_deref())),
        None if root_changed => match existing.antigravity_project_id.as_deref() {
            Some(pid) if is_standalone_antigravity_project_id(pid) => (pid != ANTIGRAVITY_STANDALONE_PROJECT_ID).then(|| Some(ANTIGRAVITY_STANDALONE_PROJECT_ID.to_string())),
            Some(_) => Some(None), None => None,
        },
        None => None,
    };
    let updated = s.store.update_workspace(&id, WorkspaceUpdatePatch {
        name: req.name, root_path: resolved_root, description: req.description,
        default_isolation: req.default_isolation, default_run_mode: req.default_run_mode,
        default_execution_mode: req.default_execution_mode, antigravity_project_id: next_pid.clone(),
    }).await?;
    s.set_workspace_execution_mode(&id, updated.default_execution_mode).await;
    if let Some(mode) = req.default_execution_mode
        && existing.default_execution_mode != mode
    {
        let _ = s.store.append_audit_event(
            &id, None, None, None, "workspace.execution_mode_changed", "human_director",
            json!({ "default_execution_mode": mode, "previous_default_execution_mode": existing.default_execution_mode }),
        ).await;
    }
    if next_pid.is_some() { invalidate_antigravity_projects_cache(Some(&resolve_antigravity_session_info(&s).await)).await; }
    Ok(Json(updated))
}

pub(super) async fn list_antigravity_projects(State(s): State<AppState>, Query(q): Query<RefreshQuery>) -> ApiResult<Json<AntigravityProjectsResponse>> {
    let (session, available, projects, workspaces) = load_session_projects_and_workspaces(&s, q.refresh.unwrap_or(false)).await?;
    let workspace_bindings = workspaces.iter().map(|ws| session.eval_binding(ws, &projects)).collect();
    Ok(Json(AntigravityProjectsResponse { available, host_project_id: session.host_project_id, host_workspace_root: session.host_workspace_root, projects, workspace_bindings }))
}

pub(super) async fn resolve_workspace_antigravity_project(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, body: Option<Json<ResolveWorkspaceProjectRequest>>,
) -> ApiResult<Json<ResolveWorkspaceProjectResponse>> {
    let (req, session) = (body.map(|Json(v)| v).unwrap_or_default(), resolve_antigravity_session_info(&state).await);
    let (mut ws, (ls_available, mut projects)) = tokio::try_join!(
        async { state.store.get_workspace(&id).await.map_err(ApiError::from) },
        async { Ok::<_, ApiError>(discover_antigravity_projects_from_ls_with_options(&session, req.refresh.unwrap_or(false)).await) },
    )?;
    let (normalized_root, create_if_missing) = (resolve_local_workspace_root_path(&ws.root_path), req.create_if_missing.unwrap_or(true));
    let ws_key = workspace_path_key(&normalized_root);
    let host_matches = session.host_workspace_root.as_deref().map(workspace_path_key).is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk == ws_key);

    let (bind_pid, invalidate, resolved, created_project, source, message) = if let Some(explicit_opt) = req.antigravity_project_id {
        let clean = normalize_antigravity_project_id(explicit_opt.as_deref());
        let (res, src, msg) = match clean.as_deref() {
            Some(pid) if is_standalone_antigravity_project_id(pid) => (true, "standalone_binding", format!("Bound workspace '{}' to standalone Antigravity conversation mode ({ANTIGRAVITY_STANDALONE_PROJECT_ID}).", ws.name)),
            Some(pid) if lokiro_runtime::is_codex_project_id(pid) => (true, "codex_explicit_binding", format!("Bound workspace '{}' to Codex project '{pid}'.", ws.name)),
            Some(pid) => (true, "explicit_binding", format!("Bound workspace '{}' to Antigravity project '{pid}'.", ws.name)),
            None => (false, "cleared", format!("Cleared Antigravity project binding on workspace '{}'.", ws.name)),
        };
        (Some(clean), true, res, false, src, msg)
    } else if let Some(m) = find_matching_project(&projects, &ws_key, false) {
        let src = if m.source.as_deref() == Some("antigravity_ls") { "ls_project_match" } else { "antigravity_local_match" };
        (Some(Some(m.id.clone())), false, true, false, src, format!("Matched and bound Antigravity project '{}' ({}) for '{normalized_root}'.", m.name, m.id))
    } else if create_if_missing && ls_available && let Some(created) = create_antigravity_project_in_ls(&session, &ws.name, &normalized_root).await {
        let (cid, cname) = (created.id.clone(), created.name.clone());
        projects.push(created);
        (Some(Some(cid.clone())), true, true, true, "ls_project_created", format!("Created and bound Antigravity project '{cname}' ({cid}) for '{normalized_root}'."))
    } else if host_matches && let Some(ref host_pid) = session.host_project_id {
        (Some(Some(host_pid.clone())), false, true, false, "host_env_matched", format!("Workspace '{normalized_root}' matches active host Antigravity project '{host_pid}'."))
    } else if let Some(m) = find_matching_project(&projects, &ws_key, true) {
        (Some(Some(m.id.clone())), false, true, false, "codex_project_match", format!("Matched and bound Codex project '{}' ({}) for '{normalized_root}' (Antigravity tasks run standalone if invoked).", m.name, m.id))
    } else if ls_available && create_if_missing && !host_matches {
        (Some(Some(ANTIGRAVITY_STANDALONE_PROJECT_ID.to_string())), false, true, false, "standalone_outside_project", format!("No separate Antigravity project exists for '{normalized_root}'; bound standalone conversation mode ({ANTIGRAVITY_STANDALONE_PROJECT_ID}) so tasks run isolated from the host project."))
    } else {
        let msg = if !ls_available {
            format!("No active Antigravity Language Server connection detected (ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN unset) to auto-discover a project for '{normalized_root}'. You can enter `antigravity_project_id` manually (or `{ANTIGRAVITY_STANDALONE_PROJECT_ID}`).")
        } else {
            format!("No Antigravity project matched '{normalized_root}'. Open this folder in Antigravity, use standalone mode (`{ANTIGRAVITY_STANDALONE_PROJECT_ID}`), or bind `antigravity_project_id` manually.")
        };
        (None, false, false, false, "unresolved", msg)
    };
    if let Some(pid_opt) = bind_pid { ws = state.store.set_workspace_antigravity_project_id(&id, pid_opt.as_deref()).await?; }
    if invalidate { invalidate_antigravity_projects_cache(Some(&session)).await; }
    let binding = session.eval_binding(&ws, &projects);
    Ok(Json(ResolveWorkspaceProjectResponse { workspace: ws, binding, resolved, created_project, source: source.to_string(), message: Some(message) }))
}
