//! Workspace-bound To-Do automated execution context resolution and runtime dispatch.
//!
//! Operates independently of `todo_items` persistence so it can be composed by schedulers
//! and REST routes without coupling execution semantics to a specific storage table.

use std::time::{Duration, Instant};

use lokiro_core::{
    AntigravityProjectDescriptor, RunMode, Workspace, WorkspaceAntigravityBinding,
    WorkspaceProjectBindingStatus,
};
use lokiro_runtime::{
    ANTIGRAVITY_STANDALONE_PROJECT_ID, is_codex_project_id, is_standalone_antigravity_project_id,
    normalize_antigravity_project_path,
};

use super::*;

/// Maximum token budget for workspace pinned Master Context docs injected into a To-Do system prompt.
const TODO_PINNED_CONTEXT_MAX_TOKENS: usize = 4_000;

/// Maximum characters preserved for optional event metadata embedded in a To-Do user prompt.
const TODO_METADATA_PROMPT_MAX_CHARS: usize = 1_500;

/// Short timeout for best-effort local Antigravity Language Server project discovery during
/// To-Do workspace context resolution so an unreachable LS never stalls automated dispatch.
const TODO_LS_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);

/// Target workspace binding specified when scheduling or executing an automated To-Do item.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TodoWorkspaceTarget {
    /// Load an existing persisted workspace by ID.
    WorkspaceId(String),
    /// Idempotently resolve or create a workspace by working path.
    WorkingPath {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_isolation: Option<IsolationMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_run_mode: Option<RunMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        antigravity_project_id: Option<String>,
    },
    /// Lightweight/global event unbound from any workspace; safely degrades to isolated `ReadOnly`.
    #[default]
    Unbound,
}

/// Resolved workspace, path, Antigravity/Codex project binding, and isolation settings for a To-Do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TodoWorkspaceExecContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Workspace>,
    pub workspace_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_root_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_binding: Option<WorkspaceAntigravityBinding>,
    pub isolation_mode: IsolationMode,
    pub run_mode: RunMode,
}

/// Input request for automated To-Do execution inside a resolved workspace (or isolated unbound) context.
#[derive(Debug, Clone)]
pub struct TodoExecRequest {
    pub todo_id: String,
    pub title: String,
    pub description: String,
    pub source: String,
    pub workspace_target: TodoWorkspaceTarget,
    pub model_override: Option<OrchestratorModelOverride>,
    pub use_mock: bool,
    pub metadata: Value,
}

impl Default for TodoExecRequest {
    fn default() -> Self {
        Self {
            todo_id: String::new(),
            title: String::new(),
            description: String::new(),
            source: "manual".to_string(),
            workspace_target: TodoWorkspaceTarget::Unbound,
            model_override: None,
            use_mock: false,
            metadata: json!({}),
        }
    }
}

/// Structured execution outcome returned by [`execute_todo_in_workspace`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TodoExecResult {
    pub todo_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub workspace_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_root_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub provider: AgentProvider,
    pub transport: AgentTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
    pub duration_ms: u64,
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
struct TodoAntigravitySessionInfo {
    ls_base_url: Option<String>,
    csrf_token: Option<String>,
    host_project_id: Option<String>,
    host_workspace_root: Option<String>,
    local_discovery_paths: Option<lokiro_runtime::LocalProjectDiscoveryPaths>,
}

/// RAII guard for ephemeral unbound sandbox directories so `Unbound` execution never pollutes
/// any workspace directory and leaves no temporary artifacts behind.
struct TempSandboxGuard(PathBuf);

impl TempSandboxGuard {
    fn create(todo_short: &str) -> Self {
        let unique = short_id(&Uuid::new_v4().to_string());
        let dir = std::env::temp_dir().join(format!("lokiro-todo-unbound-{todo_short}-{unique}"));
        let _ = std::fs::create_dir_all(&dir);
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempSandboxGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn normalize_ls_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.trim_end_matches('/').to_string())
    } else {
        Some(format!("http://{}", trimmed.trim_end_matches('/')))
    }
}

async fn resolve_todo_antigravity_session(state: &AppState) -> TodoAntigravitySessionInfo {
    if let Some(ov) = state.antigravity_session_override.read().await.clone() {
        return TodoAntigravitySessionInfo {
            ls_base_url: ov.ls_base_url.as_deref().and_then(normalize_ls_base_url),
            csrf_token: clean_non_empty_str(ov.csrf_token.as_deref()),
            host_project_id: clean_non_empty_str(ov.host_project_id.as_deref()),
            host_workspace_root: ov
                .host_workspace_root
                .as_deref()
                .map(crate::workspace_path::resolve_local_workspace_root_path)
                .filter(|s| !s.is_empty()),
            local_discovery_paths: ov.local_discovery_paths,
        };
    }

    let conv_override = state.antigravity_conversation_override.read().await.clone();
    let host_workspace_root = conv_override
        .as_ref()
        .and_then(|a| a.host_workspace_root())
        .map(|p| crate::workspace_path::resolve_local_workspace_root_path(&p.to_string_lossy()))
        .filter(|s| !s.is_empty())
        .or_else(crate::workspace_path::resolve_host_workspace_root);
    let host_project_id = conv_override
        .as_ref()
        .and_then(|a| a.default_project_id())
        .and_then(|s| clean_non_empty_str(Some(s)))
        .or_else(crate::workspace_path::host_antigravity_project_id);

    TodoAntigravitySessionInfo {
        ls_base_url: std::env::var("ANTIGRAVITY_LS_ADDRESS")
            .ok()
            .as_deref()
            .and_then(normalize_ls_base_url),
        csrf_token: std::env::var("ANTIGRAVITY_CSRF_TOKEN")
            .ok()
            .and_then(|s| clean_non_empty_str(Some(&s))),
        host_project_id,
        host_workspace_root,
        local_discovery_paths: Some(lokiro_runtime::LocalProjectDiscoveryPaths::detect_from_env()),
    }
}

fn to_project_descriptor(p: lokiro_runtime::AntigravityProjectInfo) -> AntigravityProjectDescriptor {
    AntigravityProjectDescriptor {
        id: p.id,
        name: p.name,
        workspace_paths: p.workspace_paths,
        provider: p.provider,
        source: p.source,
        remote_host: p.remote_host,
    }
}

fn merge_project_descriptor(
    by_id: &mut HashMap<String, usize>,
    projects: &mut Vec<AntigravityProjectDescriptor>,
    incoming: AntigravityProjectDescriptor,
) {
    if let Some(&idx) = by_id.get(&incoming.id) {
        let existing = &mut projects[idx];
        let existing_had_paths = !existing.workspace_paths.is_empty();
        if (existing.name == existing.id
            || (!existing_had_paths && !incoming.workspace_paths.is_empty()))
            && !incoming.name.is_empty()
            && incoming.name != incoming.id
        {
            existing.name = incoming.name;
        }
        if existing.provider.is_none() && incoming.provider.is_some() {
            existing.provider = incoming.provider;
        }
        if existing.source.is_none() && incoming.source.is_some() {
            existing.source = incoming.source;
        }
        if existing.remote_host.is_none() && incoming.remote_host.is_some() {
            existing.remote_host = incoming.remote_host;
        }
        for path in incoming.workspace_paths {
            let key = crate::workspace_path::workspace_path_key(&normalize_antigravity_project_path(
                &path,
            ));
            if !key.is_empty()
                && !existing.workspace_paths.iter().any(|p| {
                    crate::workspace_path::workspace_path_key(&normalize_antigravity_project_path(
                        p,
                    )) == key
                })
            {
                existing.workspace_paths.push(path);
            }
        }
    } else {
        by_id.insert(incoming.id.clone(), projects.len());
        projects.push(incoming);
    }
}

async fn call_ls_connect_json(
    base_url: &str,
    csrf_token: &str,
    service: &str,
    method: &str,
    body: &Value,
) -> Result<Value, (Option<reqwest::StatusCode>, String)> {
    let url = format!("{base_url}/{service}/{method}");
    let resp = lokiro_runtime::local_http_client()
        .post(&url)
        .timeout(TODO_LS_DISCOVERY_TIMEOUT)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", csrf_token)
        .json(body)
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

async fn probe_ls_projects(base_url: &str, csrf: &str) -> (bool, Vec<AntigravityProjectDescriptor>) {
    let mut ls_available = false;
    let mut parsed_projects = Vec::new();
    for (svc, method, body, from_convs) in [
        ("product.v1.ProjectService", "ListProjects", json!({}), false),
        ("product.v1.ConversationService", "ListProjects", json!({}), false),
        ("product.v1.ConversationService", "ListConversations", json!({ "pageSize": 100 }), true),
    ] {
        match call_ls_connect_json(base_url, csrf, svc, method, &body).await {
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

fn enrich_projects_with_host_session(
    projects: &mut Vec<AntigravityProjectDescriptor>,
    session: &TodoAntigravitySessionInfo,
) {
    let Some(host_pid) = session
        .host_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_standalone_antigravity_project_id(s))
    else {
        return;
    };
    let host_root = session
        .host_workspace_root
        .as_deref()
        .map(normalize_antigravity_project_path)
        .filter(|s| !s.is_empty());

    if let Some(existing) = projects.iter_mut().find(|p| p.id == host_pid) {
        let had_paths = !existing.workspace_paths.is_empty();
        if let Some(ref root) = host_root {
            let key = crate::workspace_path::workspace_path_key(root);
            if !key.is_empty()
                && !existing.workspace_paths.iter().any(|p| {
                    crate::workspace_path::workspace_path_key(&normalize_antigravity_project_path(
                        p,
                    )) == key
                })
            {
                existing.workspace_paths.push(root.clone());
            }
            if existing.name == existing.id || !had_paths {
                existing.name = crate::workspace_path::default_workspace_name_from_path(root);
            }
        }
        if existing.provider.is_none() {
            existing.provider = Some("antigravity".to_string());
        }
    } else if let Some(root) = host_root {
        projects.push(AntigravityProjectDescriptor {
            id: host_pid.to_string(),
            name: crate::workspace_path::default_workspace_name_from_path(&root),
            workspace_paths: vec![root],
            provider: Some("antigravity".to_string()),
            source: Some("host_env".to_string()),
            remote_host: None,
        });
    }
}

async fn discover_todo_antigravity_projects(
    session: &TodoAntigravitySessionInfo,
) -> Vec<AntigravityProjectDescriptor> {
    let ls_fut = async {
        if let (Some(base_url), Some(csrf)) =
            (session.ls_base_url.as_deref(), session.csrf_token.as_deref())
        {
            probe_ls_projects(base_url, csrf).await
        } else {
            (false, Vec::new())
        }
    };
    let local_fut = async {
        if let Some(ref paths) = session.local_discovery_paths {
            lokiro_runtime::project_discovery::discover_local_projects(paths).await
        } else {
            Vec::new()
        }
    };

    let ((ls_available, ls_projects), local_projects) = tokio::join!(ls_fut, local_fut);

    let mut projects = Vec::new();
    let mut by_id = HashMap::new();
    for desc in ls_projects {
        merge_project_descriptor(&mut by_id, &mut projects, desc);
    }
    for info in local_projects {
        merge_project_descriptor(&mut by_id, &mut projects, to_project_descriptor(info));
    }

    if ls_available || !projects.is_empty() {
        enrich_projects_with_host_session(&mut projects, session);
    }

    projects
}

/// Ensures cross-host workspaces without an explicit project binding always expose a clear
/// standalone (`outside-of-project`) conversation fallback hint in `binding.warning`.
fn ensure_cross_host_standalone_warning(
    binding: &mut WorkspaceAntigravityBinding,
    effective_project_id: Option<&str>,
) {
    if effective_project_id.is_some() {
        return;
    }
    let ws_key = crate::workspace_path::workspace_path_key(&binding.normalized_root_path);
    let host_key = binding
        .host_workspace_root
        .as_deref()
        .map(crate::workspace_path::workspace_path_key);
    let is_cross_host = host_key
        .as_deref()
        .is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk != ws_key);
    if !is_cross_host {
        return;
    }

    let fallback_hint = format!(
        "Falling back to standalone (`{ANTIGRAVITY_STANDALONE_PROJECT_ID}`) conversation mode to isolate this workspace from the host session."
    );
    match binding.warning.as_mut() {
        Some(warn) => {
            if !warn.contains(ANTIGRAVITY_STANDALONE_PROJECT_ID) {
                warn.push(' ');
                warn.push_str(&fallback_hint);
            }
        }
        None => {
            binding.warning = Some(format!(
                "Workspace '{}' ({}) differs from host workspace and has no bound Antigravity project. {fallback_hint}",
                binding.workspace_name, binding.normalized_root_path
            ));
        }
    }
}

/// Resolves a [`TodoWorkspaceTarget`] into a [`TodoWorkspaceExecContext`] with canonicalized
/// root path, isolation/run modes, and evaluated Antigravity/Codex project binding status.
///
/// - [`TodoWorkspaceTarget::WorkspaceId`] loads an existing workspace by ID.
/// - [`TodoWorkspaceTarget::WorkingPath`] idempotently resolves or creates a workspace via
///   [`crate::workspace_path::resolve_or_create_workspace_in_store`].
/// - [`TodoWorkspaceTarget::Unbound`] degrades safely to `IsolationMode::ReadOnly` with no
///   workspace directory binding.
pub async fn resolve_todo_workspace_context(
    state: &AppState,
    target: &TodoWorkspaceTarget,
) -> LokiroResult<TodoWorkspaceExecContext> {
    let (workspace, workspace_created, normalized_root_path) = match target {
        TodoWorkspaceTarget::Unbound => {
            return Ok(TodoWorkspaceExecContext {
                workspace: None,
                workspace_created: false,
                normalized_root_path: None,
                antigravity_project_id: None,
                project_binding: None,
                isolation_mode: IsolationMode::ReadOnly,
                run_mode: RunMode::Default,
            });
        }
        TodoWorkspaceTarget::WorkspaceId(raw_id) => {
            let trimmed = raw_id.trim();
            if trimmed.is_empty() {
                return Err(LokiroError::Validation(
                    "workspace_id must not be empty".to_string(),
                ));
            }
            let ws = state.store.get_workspace(trimmed).await?;
            let normalized = crate::workspace_path::resolve_local_workspace_root_path(&ws.root_path);
            let normalized = if normalized.is_empty() { ws.root_path.clone() } else { normalized };
            (ws, false, normalized)
        }
        TodoWorkspaceTarget::WorkingPath {
            path,
            name,
            default_isolation,
            default_run_mode,
            antigravity_project_id,
        } => {
            crate::workspace_path::resolve_or_create_workspace_in_store(
                &state.store,
                path,
                name.as_deref(),
                None,
                *default_isolation,
                *default_run_mode,
                antigravity_project_id.as_deref(),
            )
            .await?
        }
    };

    let session = resolve_todo_antigravity_session(state).await;
    let projects = discover_todo_antigravity_projects(&session).await;
    let mut binding = crate::workspace_path::evaluate_workspace_antigravity_binding(
        &workspace,
        &projects,
        session.host_project_id.as_deref(),
        session.host_workspace_root.as_deref(),
    );

    let mut effective_project_id = crate::workspace_path::normalize_antigravity_project_id(
        workspace.antigravity_project_id.as_deref(),
    );
    if effective_project_id.is_none()
        && let Ok(profiles) = state.store.list_connector_profiles(&workspace.id).await
    {
        for prof in profiles {
            if prof.enabled
                && prof.provider == AgentProvider::Antigravity
                && let Some(pid) = read_nonempty_json_str(&prof.extra_config, "antigravity_project_id")
                    .or_else(|| read_nonempty_json_str(&prof.extra_config, "project_id"))
            {
                effective_project_id =
                    crate::workspace_path::normalize_antigravity_project_id(Some(&pid));
                break;
            }
        }
    }
    if effective_project_id.is_none()
        && binding.status == WorkspaceProjectBindingStatus::HostMatched
    {
        effective_project_id = binding.host_antigravity_project_id.clone();
    }

    ensure_cross_host_standalone_warning(&mut binding, effective_project_id.as_deref());

    let isolation_mode = workspace.default_isolation;
    let run_mode = workspace.default_run_mode;

    Ok(TodoWorkspaceExecContext {
        workspace: Some(workspace),
        workspace_created,
        normalized_root_path: Some(normalized_root_path),
        antigravity_project_id: effective_project_id,
        project_binding: Some(binding),
        isolation_mode,
        run_mode,
    })
}

fn ensure_conversation_tag(meta: &mut Value, tag: &str) {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return;
    }
    if !meta.is_object() {
        *meta = json!({});
    }
    if let Some(obj) = meta.as_object_mut() {
        let entry = obj
            .entry("conversation_tags".to_string())
            .or_insert_with(|| json!([]));
        if let Some(arr) = entry.as_array_mut() {
            if !arr.iter().any(|v| v.as_str() == Some(trimmed)) {
                arr.push(json!(trimmed));
            }
        } else {
            *entry = json!([trimmed]);
        }
    }
}

struct RenderedPinnedContext {
    rendered: String,
    doc_ids: Vec<String>,
    doc_slugs: Vec<String>,
}

fn render_pinned_master_context_summary(
    docs: &[MasterContextDoc],
    max_tokens: usize,
) -> RenderedPinnedContext {
    let mut pinned_docs: Vec<&MasterContextDoc> = docs.iter().filter(|d| d.pinned).collect();
    pinned_docs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));

    let mut remaining = max_tokens;
    let mut blocks = Vec::new();
    let mut doc_ids = Vec::new();
    let mut doc_slugs = Vec::new();
    let pinned_len = pinned_docs.len();

    for (idx, doc) in pinned_docs.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        let block = format!("### {} ({})\n{}", doc.title, doc.slug, doc.content.trim());
        let tok = estimate_tokens(&block);
        let rem_docs = pinned_len - idx;
        let doc_cap = if rem_docs > 1 && tok > remaining {
            (remaining / rem_docs).max(256.min(remaining))
        } else {
            remaining
        };
        if tok <= doc_cap {
            remaining = remaining.saturating_sub(tok);
            blocks.push(block);
            doc_ids.push(doc.id.clone());
            doc_slugs.push(doc.slug.clone());
        } else {
            let trimmed = truncate_to_token_budget(&block, doc_cap);
            let used = estimate_tokens(&trimmed);
            if used > 0 {
                remaining = remaining.saturating_sub(used);
                blocks.push(trimmed);
                doc_ids.push(doc.id.clone());
                doc_slugs.push(doc.slug.clone());
            }
        }
    }

    let rendered = if blocks.is_empty() {
        "(No pinned context docs)".to_string()
    } else {
        blocks.join("\n\n")
    };

    RenderedPinnedContext { rendered, doc_ids, doc_slugs }
}

struct TodoPromptInput<'a> {
    port: u16,
    todo_id: &'a str,
    title: &'a str,
    description: &'a str,
    source: &'a str,
    ws_ctx: &'a TodoWorkspaceExecContext,
    working_dir: &'a Path,
    pinned_ctx: Option<&'a RenderedPinnedContext>,
    user_metadata: &'a Value,
}

fn build_todo_prompts(input: &TodoPromptInput<'_>) -> (String, String) {
    let TodoPromptInput {
        port,
        todo_id,
        title,
        description,
        source,
        ws_ctx,
        working_dir,
        pinned_ctx,
        user_metadata,
    } = *input;
    let system_prompt = if let Some(ref ws) = ws_ctx.workspace {
        let root_display = ws_ctx
            .normalized_root_path
            .as_deref()
            .unwrap_or(ws.root_path.as_str());
        let project_line = match ws_ctx.antigravity_project_id.as_deref() {
            Some(pid) if is_codex_project_id(pid) => format!("Bound Codex Project ID: `{pid}`\n"),
            Some(pid) => format!("Bound Antigravity Project ID: `{pid}`\n"),
            None => String::new(),
        };
        let binding_note = ws_ctx
            .project_binding
            .as_ref()
            .and_then(|b| b.warning.as_deref())
            .map(|w| format!("Project Binding Notice: {w}\n"))
            .unwrap_or_default();
        let isolation_note = if ws_ctx.isolation_mode == IsolationMode::ReadOnly {
            "Execution Constraint: STRICT READ-ONLY (`read_only`). Do NOT modify, create, or delete any files.\n"
        } else {
            "Execution Constraint: Stay strictly inside the bound workspace directory.\n"
        };
        let master_context = pinned_ctx
            .map(|p| p.rendered.as_str())
            .unwrap_or("(No pinned context docs)");
        format!(
            "Lokiro Workspace `{ws_id}` | MCP Server URL: `http://127.0.0.1:{port}/mcp`\n\
             Workspace Name: `{ws_name}` | Workspace Root Path: `{root_display}`\n\
             Isolation Mode: `{iso}` | Run Mode: `{run_mode}`\n\
             {project_line}{binding_note}{isolation_note}\n\
             ## Master Context\n\
             {master_context}",
            ws_id = ws.id,
            ws_name = ws.name,
            iso = ws_ctx.isolation_mode.as_str(),
            run_mode = ws_ctx.run_mode.as_str(),
        )
    } else {
        format!(
            "Lokiro To-Do Automated Execution (Unbound Global Context)\n\
             Isolation Mode: `read_only` | Run Mode: `default`\n\
             Antigravity Session Mode: standalone (`{ANTIGRAVITY_STANDALONE_PROJECT_ID}`)\n\
             Execution Constraint: This To-Do is NOT bound to any workspace. Run strictly in read-only \
             standalone mode and NEVER read, modify, create, or delete files inside any other workspace directory."
        )
    };

    let mut clean_meta = user_metadata.clone();
    if let Some(obj) = clean_meta.as_object_mut() {
        obj.remove("mock_write_file");
    }
    let metadata_section = if clean_meta.is_null()
        || clean_meta.as_object().is_some_and(|m| m.is_empty())
    {
        String::new()
    } else {
        let pretty = serde_json::to_string_pretty(&clean_meta).unwrap_or_default();
        if pretty.is_empty() {
            String::new()
        } else {
            format!(
                "\n\n## Event Metadata\n```json\n{}\n```",
                truncate_text_bounded(&pretty, TODO_METADATA_PROMPT_MAX_CHARS)
            )
        }
    };

    let scope_line = if let Some(ref ws) = ws_ctx.workspace {
        format!(
            "Workspace: `{}` (`{}`)\nWorking directory: `{}`",
            ws.name,
            ws.id,
            working_dir.display()
        )
    } else {
        "Execution Scope: Unbound (isolated read-only standalone context)".to_string()
    };

    let desc_body = if description.trim().is_empty() {
        "(No additional description)"
    } else {
        description.trim()
    };

    let user_prompt = format!(
        "You are automatically processing Lokiro To-Do item `{todo_id}` (Source: `{source}`).\n\
         {scope_line}\n\n\
         ## To-Do\n\
         Title: {title}\n\
         Description: {desc_body}{metadata_section}\n\n\
         ## Instructions\n\
         1. Process this To-Do item autonomously within the declared scope and isolation mode.\n\
         2. Return a concise, structured summary of the actions taken and final result."
    );

    (system_prompt, user_prompt)
}

fn enrich_result_raw_output(
    raw_output: Option<Value>,
    todo_context: Value,
) -> Option<Value> {
    match raw_output {
        Some(Value::Object(mut map)) => {
            map.insert("todo_context".to_string(), todo_context);
            Some(Value::Object(map))
        }
        Some(other) => Some(json!({ "adapter_output": other, "todo_context": todo_context })),
        None => Some(json!({ "todo_context": todo_context })),
    }
}

/// Executes an automated To-Do item strictly within its resolved workspace directory, isolation
/// mode, pinned Master Context, and Antigravity/Codex project binding context.
///
/// - Bound workspaces enrich metadata via [`enrich_workspace_exec_metadata`], inject pinned
///   Master Context docs into `system_prompt`, emit `todo.exec_started` / `todo.exec_completed` /
///   `todo.exec_failed` audit events, record Antigravity project outcomes (with auto-writeback),
///   and record LLM usage telemetry.
/// - [`TodoWorkspaceTarget::Unbound`] executes safely in `IsolationMode::ReadOnly` inside an
///   ephemeral sandbox directory with standalone (`outside-of-project`) Antigravity metadata and
///   never triggers `audit_events` or `llm_usage_records` foreign-key errors.
pub async fn execute_todo_in_workspace(
    state: &AppState,
    req: TodoExecRequest,
) -> LokiroResult<TodoExecResult> {
    let started_instant = Instant::now();
    let started_at = Utc::now();

    let title = req.title.trim().to_string();
    if title.is_empty() {
        return Err(LokiroError::Validation(
            "todo title must not be empty".to_string(),
        ));
    }
    let todo_id = if req.todo_id.trim().is_empty() {
        Uuid::new_v4().to_string()
    } else {
        req.todo_id.trim().to_string()
    };
    let source = clean_non_empty_str(Some(&req.source)).unwrap_or_else(|| "manual".to_string());
    let todo_short = short_id(&todo_id);
    let step_id = format!("todo-{todo_short}");
    let agent_id = format!("todo-worker-{todo_short}");
    let actor = format!("todo:{source}");

    let ws_ctx = resolve_todo_workspace_context(state, &req.workspace_target).await?;

    let mut exec_metadata = if req.metadata.is_object() {
        req.metadata.clone()
    } else {
        json!({})
    };

    // Strictly enforce ReadOnly: strip any mock file write directive so read-only / unbound todos
    // never perform filesystem writes.
    if ws_ctx.isolation_mode == IsolationMode::ReadOnly
        && let Some(obj) = exec_metadata.as_object_mut()
    {
        obj.remove("mock_write_file");
    }

    let mut _unbound_sandbox: Option<TempSandboxGuard> = None;
    let (workspace_root, working_dir, pinned_ctx) = if let Some(ref ws) = ws_ctx.workspace {
        let root_str = ws_ctx
            .normalized_root_path
            .as_deref()
            .unwrap_or(ws.root_path.as_str());
        let resolved_ws_root =
            enrich_workspace_exec_metadata(state, &mut exec_metadata, &ws.id, Path::new(root_str))
                .await;

        // If the workspace matched the active host session (or connector profile resolved a project)
        // and `enrich_workspace_exec_metadata` did not set `antigravity_project_id`, propagate it.
        if let Some(ref pid) = ws_ctx.antigravity_project_id
            && read_nonempty_json_str(&exec_metadata, "antigravity_project_id").is_none()
            && let Some(obj) = exec_metadata.as_object_mut()
        {
            obj.insert("antigravity_project_id".to_string(), json!(pid));
        }

        let docs = state
            .store
            .list_context_docs(&ws.id)
            .await
            .unwrap_or_default();
        let pinned = render_pinned_master_context_summary(&docs, TODO_PINNED_CONTEXT_MAX_TOKENS);
        let workdir = resolved_ws_root.clone();
        (resolved_ws_root, workdir, Some(pinned))
    } else {
        clear_exec_conversation_title_override(&mut exec_metadata);
        let host_root = resolve_effective_host_workspace_root(state).await;
        if let Some(obj) = exec_metadata.as_object_mut() {
            obj.remove("workspace_id");
            obj.remove("workspace_name");
            obj.remove("workspace_root");
            obj.remove("project_id");
            obj.insert(
                "antigravity_project_id".to_string(),
                json!(ANTIGRAVITY_STANDALONE_PROJECT_ID),
            );
            obj.insert("todo_unbound".to_string(), json!(true));
            if let Some(ref hr) = host_root {
                obj.insert("host_workspace_root".to_string(), json!(hr));
            }
        }
        ensure_conversation_tag(&mut exec_metadata, "todo:unbound");
        let sandbox = TempSandboxGuard::create(&todo_short);
        let dir = sandbox.path().to_path_buf();
        _unbound_sandbox = Some(sandbox);
        (dir.clone(), dir, None)
    };

    ensure_conversation_tag(&mut exec_metadata, &format!("todo:{todo_short}"));
    if let Some(obj) = exec_metadata.as_object_mut() {
        obj.insert("todo_id".to_string(), json!(todo_id));
        obj.insert("todo_source".to_string(), json!(source));
        obj.insert(
            "isolation_mode".to_string(),
            json!(ws_ctx.isolation_mode.as_str()),
        );
        obj.insert("run_mode".to_string(), json!(ws_ctx.run_mode.as_str()));
    }

    let synthetic_ws_id = ws_ctx
        .workspace
        .as_ref()
        .map(|w| w.id.clone())
        .unwrap_or_else(|| "unbound".to_string());

    let effective_override = if req.use_mock {
        Some(OrchestratorModelOverride {
            provider: Some(AgentProvider::Mock),
            model: req.model_override.as_ref().and_then(|o| o.model.clone()),
            effort: req.model_override.as_ref().and_then(|o| o.effort),
        })
    } else {
        req.model_override.clone()
    };

    let synthetic_task = TaskNode {
        id: step_id.clone(),
        workspace_id: synthetic_ws_id.clone(),
        title: compact_readable_title(&title, 44),
        description: req.description.clone(),
        status: TaskStatus::Ready,
        priority: 0,
        isolation_mode: ws_ctx.isolation_mode,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: Default::default(),
        write_scope: Vec::new(),
        read_scope: Vec::new(),
        context_doc_ids: pinned_ctx
            .as_ref()
            .map(|p| p.doc_ids.clone())
            .unwrap_or_default(),
        assigned_agent_id: Some(agent_id.clone()),
        preferred_provider: effective_override.as_ref().and_then(|o| o.provider),
        created_by_type: TaskAuthorType::Human,
        created_by_id: actor.clone(),
        parent_task_id: None,
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: exec_metadata.clone(),
        created_at: started_at,
        updated_at: started_at,
    };

    let mut binding = resolve_live_binding(
        state,
        &synthetic_ws_id,
        &workspace_root,
        &synthetic_task,
        effective_override.as_ref(),
    )
    .await;

    // Fallback: if Antigravity live execution was requested and only `antigravity_session_override`
    // was configured (without `antigravity_conversation_override`), synthesize an adapter directly
    // so isolated session overrides never fall through to process-global env vars.
    let has_conv_override = state
        .antigravity_conversation_override
        .read()
        .await
        .is_some();
    if !req.use_mock
        && binding.provider == AgentProvider::Antigravity
        && !has_conv_override
        && (binding.transport != AgentTransport::AntigravityCli || binding.adapter.is_none())
        && let Some(ov) = state.antigravity_session_override.read().await.clone()
        && let (Some(base_url), Some(csrf)) = (
            ov.ls_base_url.as_deref().and_then(normalize_ls_base_url),
            clean_non_empty_str(ov.csrf_token.as_deref()),
        )
    {
        let mut ag = AntigravityConversationAdapter::with_endpoint(
            base_url,
            csrf,
            clean_non_empty_str(ov.host_project_id.as_deref()),
        )
        .with_auto_resolve_project(true);
        if let Some(hr) = ov
            .host_workspace_root
            .as_deref()
            .map(crate::workspace_path::resolve_local_workspace_root_path)
            .filter(|s| !s.is_empty())
        {
            ag = ag.with_host_workspace_root(hr);
        }
        if let Some(paths) = ov.local_discovery_paths {
            ag = ag.with_local_discovery_paths(paths);
        }
        binding.transport = AgentTransport::AntigravityConversation;
        binding.telemetry = resolve_model_telemetry(
            AgentProvider::Antigravity,
            AgentTransport::AntigravityConversation,
            binding.telemetry.configured_model.clone(),
            binding.effort,
        );
        binding.model = binding.telemetry.effective_model.clone();
        binding.adapter = Some(Box::new(ag));
        binding.fallback_reason = None;
    }

    let pinned_doc_ids = pinned_ctx
        .as_ref()
        .map(|p| p.doc_ids.clone())
        .unwrap_or_default();
    let pinned_doc_slugs = pinned_ctx
        .as_ref()
        .map(|p| p.doc_slugs.clone())
        .unwrap_or_default();
    let project_binding_status = ws_ctx.project_binding.as_ref().map(|b| b.status);
    let ws_id_opt = ws_ctx.workspace.as_ref().map(|w| w.id.clone());

    if let Some(ref ws_id) = ws_id_opt {
        let _ = state
            .store
            .append_audit_event(
                ws_id,
                None,
                None,
                Some(&agent_id),
                "todo.exec_started",
                &actor,
                json!({
                    "todo_id": todo_id,
                    "title": title,
                    "source": source,
                    "workspace_id": ws_id,
                    "workspace_created": ws_ctx.workspace_created,
                    "normalized_root_path": ws_ctx.normalized_root_path,
                    "working_dir": working_dir.to_string_lossy(),
                    "isolation_mode": ws_ctx.isolation_mode,
                    "run_mode": ws_ctx.run_mode,
                    "provider": binding.provider,
                    "transport": binding.transport,
                    "model": binding.model,
                    "antigravity_project_id": ws_ctx.antigravity_project_id,
                    "project_binding_status": project_binding_status,
                    "pinned_doc_ids": pinned_doc_ids,
                    "pinned_doc_count": pinned_doc_ids.len(),
                    "use_mock": req.use_mock,
                }),
            )
            .await;
    }

    let Some(adapter) = binding.adapter else {
        let err_msg = binding.fallback_reason.unwrap_or_else(|| {
            format!(
                "no executable runtime adapter available for provider '{}' (transport '{}')",
                binding.provider.as_str(),
                binding.transport.as_str()
            )
        });
        let duration_ms = started_instant.elapsed().as_millis() as u64;
        if let Some(ref ws_id) = ws_id_opt {
            let _ = state
                .store
                .append_audit_event(
                    ws_id,
                    None,
                    None,
                    Some(&agent_id),
                    "todo.exec_failed",
                    &actor,
                    json!({
                        "todo_id": todo_id,
                        "title": title,
                        "source": source,
                        "workspace_id": ws_id,
                        "working_dir": working_dir.to_string_lossy(),
                        "provider": binding.provider,
                        "transport": binding.transport,
                        "model": binding.model,
                        "duration_ms": duration_ms,
                        "error": err_msg,
                    }),
                )
                .await;
        }
        return Ok(TodoExecResult {
            todo_id,
            workspace_id: ws_id_opt,
            workspace_created: ws_ctx.workspace_created,
            normalized_root_path: ws_ctx.normalized_root_path,
            antigravity_project_id: ws_ctx.antigravity_project_id,
            conversation_id: None,
            provider: binding.provider,
            transport: binding.transport,
            model: binding.model,
            summary: String::new(),
            raw_output: None,
            duration_ms,
            succeeded: false,
            error: Some(err_msg),
        });
    };

    let (system_prompt, user_prompt) = build_todo_prompts(&TodoPromptInput {
        port: state.http_port,
        todo_id: &todo_id,
        title: &title,
        description: &req.description,
        source: &source,
        ws_ctx: &ws_ctx,
        working_dir: &working_dir,
        pinned_ctx: pinned_ctx.as_ref(),
        user_metadata: &req.metadata,
    });
    let prompt_for_usage = format!("{system_prompt}\n\n{user_prompt}");
    let cache_key = ws_id_opt
        .as_deref()
        .map(|ws_id| derive_prefix_cache_key(ws_id, &system_prompt));

    let (events_tx, mut events_rx) = mpsc::channel::<AdapterEvent>(64);
    let observed_state = tokio::spawn(async move {
        let mut conv_id: Option<String> = None;
        let mut model: Option<String> = None;
        while let Some(evt) = events_rx.recv().await {
            match evt {
                AdapterEvent::ConversationState {
                    conversation_id,
                    model: m,
                    ..
                } => {
                    if !conversation_id.trim().is_empty() {
                        conv_id = Some(conversation_id);
                    }
                    if let Some(clean_m) = clean_non_empty_str(m.as_deref()) {
                        model = Some(clean_m);
                    }
                }
                AdapterEvent::Completed {
                    raw_output: Some(ref raw),
                    ..
                } => {
                    if let Some(cid) = read_nonempty_json_str(raw, "conversation_id") {
                        conv_id = Some(cid);
                    }
                    if let Some(m) = lokiro_core::read_first_nonempty_json_str(
                        raw,
                        &["effective_model", "resolved_model", "model"],
                    ) {
                        model = Some(m);
                    }
                }
                _ => {}
            }
        }
        (conv_id, model)
    });

    let conversation_tags = exec_metadata
        .get("conversation_tags")
        .cloned()
        .unwrap_or_else(|| json!([]));

    let ctx = ExecutionContext {
        workspace_id: synthetic_ws_id,
        run_id: None,
        step_id: step_id.clone(),
        agent_id: agent_id.clone(),
        task: synthetic_task,
        workspace_root: workspace_root.clone(),
        working_dir: working_dir.clone(),
        mcp_server_url: ws_id_opt
            .as_ref()
            .map(|_| format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: user_prompt,
        system_prompt: Some(system_prompt),
        session_continuation: None,
        cache_key,
        conversation_history: Vec::new(),
        model: binding.telemetry.adapter_model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: exec_metadata,
    };

    let exec_result = adapter.execute(ctx, events_tx).await;
    let (observed_conv_id, observed_model) = observed_state.await.unwrap_or((None, None));
    let duration_ms = started_instant.elapsed().as_millis() as u64;

    match exec_result {
        Ok(outcome) => {
            let mut tel_state = RuntimeTelemetryState::new(binding.telemetry.clone());
            if let Some(cid) = observed_conv_id {
                tel_state.conversation_id = Some(cid);
            }
            if let Some(m) = observed_model {
                tel_state.telemetry.apply_conversation_state(Some(&m));
            }
            tel_state.merge_outcome(&outcome);

            let effective_model = tel_state
                .telemetry
                .effective_model
                .clone()
                .or_else(|| binding.model.clone());
            let conversation_id = tel_state.conversation_id.clone();

            if let Some(ref ws_id) = ws_id_opt {
                record_antigravity_project_outcome(
                    state,
                    ws_id,
                    None,
                    None,
                    Some(&agent_id),
                    "todo_exec",
                    &outcome,
                )
                .await;
                record_step_usage(
                    state,
                    ws_id,
                    None,
                    None,
                    Some(&step_id),
                    Some(&agent_id),
                    binding.provider,
                    binding.transport,
                    effective_model.as_deref(),
                    "todo_exec",
                    &prompt_for_usage,
                    &outcome,
                )
                .await;
            }

            let resolved_project_id = outcome
                .raw_output
                .as_ref()
                .and_then(|raw| {
                    read_nonempty_json_str(raw, "project_id")
                        .or_else(|| read_nonempty_json_str(raw, "returned_project_id"))
                        .or_else(|| {
                            let src = read_nonempty_json_str(raw, "project_resolution_source")?;
                            matches!(
                                src.as_str(),
                                "standalone_outside_project" | "standalone_binding"
                            )
                            .then(|| ANTIGRAVITY_STANDALONE_PROJECT_ID.to_string())
                        })
                })
                .or_else(|| ws_ctx.antigravity_project_id.clone());

            let final_project_id = if resolved_project_id.is_some() {
                resolved_project_id
            } else if let Some(ref ws_id) = ws_id_opt {
                state
                    .store
                    .get_workspace(ws_id)
                    .await
                    .ok()
                    .and_then(|w| w.antigravity_project_id)
            } else {
                None
            };

            if let Some(ref ws_id) = ws_id_opt {
                let _ = state
                    .store
                    .append_audit_event(
                        ws_id,
                        None,
                        None,
                        Some(&agent_id),
                        "todo.exec_completed",
                        &actor,
                        json!({
                            "todo_id": todo_id,
                            "title": title,
                            "source": source,
                            "workspace_id": ws_id,
                            "working_dir": working_dir.to_string_lossy(),
                            "provider": binding.provider,
                            "transport": binding.transport,
                            "model": effective_model,
                            "conversation_id": conversation_id,
                            "antigravity_project_id": final_project_id,
                            "duration_ms": duration_ms,
                            "summary": outcome.summary,
                            "changed_files": outcome.changed_files,
                        }),
                    )
                    .await;
            }

            let todo_context_meta = json!({
                "workspace_id": ws_id_opt,
                "working_dir": ws_ctx.normalized_root_path.as_deref(),
                "isolation_mode": ws_ctx.isolation_mode,
                "run_mode": ws_ctx.run_mode,
                "antigravity_project_id": final_project_id,
                "project_binding_status": project_binding_status,
                "pinned_doc_ids": pinned_doc_ids,
                "pinned_doc_slugs": pinned_doc_slugs,
                "pinned_context_injected": !pinned_doc_ids.is_empty(),
                "conversation_tags": conversation_tags,
            });
            let enriched_raw = enrich_result_raw_output(outcome.raw_output, todo_context_meta);

            Ok(TodoExecResult {
                todo_id,
                workspace_id: ws_id_opt,
                workspace_created: ws_ctx.workspace_created,
                normalized_root_path: ws_ctx.normalized_root_path,
                antigravity_project_id: final_project_id,
                conversation_id,
                provider: binding.provider,
                transport: binding.transport,
                model: effective_model,
                summary: outcome.summary,
                raw_output: enriched_raw,
                duration_ms,
                succeeded: true,
                error: None,
            })
        }
        Err(err) => {
            let err_msg = err.to_string();
            let effective_model = observed_model.or(binding.model);
            if let Some(ref ws_id) = ws_id_opt {
                let _ = state
                    .store
                    .append_audit_event(
                        ws_id,
                        None,
                        None,
                        Some(&agent_id),
                        "todo.exec_failed",
                        &actor,
                        json!({
                            "todo_id": todo_id,
                            "title": title,
                            "source": source,
                            "workspace_id": ws_id,
                            "working_dir": working_dir.to_string_lossy(),
                            "provider": binding.provider,
                            "transport": binding.transport,
                            "model": effective_model,
                            "conversation_id": observed_conv_id,
                            "duration_ms": duration_ms,
                            "error": err_msg,
                        }),
                    )
                    .await;
            }
            Ok(TodoExecResult {
                todo_id,
                workspace_id: ws_id_opt,
                workspace_created: ws_ctx.workspace_created,
                normalized_root_path: ws_ctx.normalized_root_path,
                antigravity_project_id: ws_ctx.antigravity_project_id,
                conversation_id: observed_conv_id,
                provider: binding.provider,
                transport: binding.transport,
                model: effective_model,
                summary: String::new(),
                raw_output: None,
                duration_ms,
                succeeded: false,
                error: Some(err_msg),
            })
        }
    }
}

/// Execution options for [`execute_persisted_todo`].
#[derive(Debug, Clone, Default)]
pub struct ExecutePersistedTodoOptions {
    /// Optional workspace override; when `None`, uses the persisted `todo.workspace_id` (or `Unbound`).
    pub workspace_target_override: Option<TodoWorkspaceTarget>,
    /// Optional model/provider/effort override; falls back to `todo.preferred_provider` when unset.
    pub model_override: Option<OrchestratorModelOverride>,
    /// When `true`, executes via the deterministic in-process mock adapter.
    pub use_mock: bool,
    /// Internal guard set by `dispatch_todo` when the workspace single-window lock is already held.
    pub skip_window_lock: bool,
}

/// Loads a persisted [`lokiro_core::TodoItem`], marks it `running`, executes it inside its
/// bound workspace (or isolated read-only unbound sandbox) via [`execute_todo_in_workspace`],
/// and persists the final status, workspace binding (if resolved from `working_path`), summary,
/// payload, and error back to `todo_items`.
pub async fn execute_persisted_todo(
    state: &AppState,
    todo_id: &str,
    opts: ExecutePersistedTodoOptions,
) -> LokiroResult<(lokiro_core::TodoItem, TodoExecResult)> {
    let todo = state.store.get_todo(todo_id).await?;

    // Validate explicit target overrides before mutating persisted status so invalid requests
    // fail cleanly without leaving the todo marked `failed`.
    if let Some(ref target) = opts.workspace_target_override {
        match target {
            TodoWorkspaceTarget::WorkspaceId(raw_id) => {
                let trimmed = raw_id.trim();
                if trimmed.is_empty() {
                    return Err(LokiroError::Validation(
                        "workspace_id must not be empty".to_string(),
                    ));
                }
                let _ = state.store.get_workspace(trimmed).await?;
            }
            TodoWorkspaceTarget::WorkingPath { path, .. } => {
                if path.trim().is_empty() {
                    return Err(LokiroError::Validation(
                        "working_path must not be empty".to_string(),
                    ));
                }
            }
            TodoWorkspaceTarget::Unbound => {}
        }
    }

    let workspace_target = opts.workspace_target_override.unwrap_or_else(|| {
        todo.workspace_id
            .clone()
            .map(TodoWorkspaceTarget::WorkspaceId)
            .unwrap_or(TodoWorkspaceTarget::Unbound)
    });

    // Enforce workspace single-window serialization on direct `execute_persisted_todo` calls too.
    let _ws_window_guard = if !opts.skip_window_lock {
        let target_ws_id = match &workspace_target {
            TodoWorkspaceTarget::WorkspaceId(ws_id) => Some(ws_id.clone()),
            TodoWorkspaceTarget::WorkingPath { path, .. } => {
                let norm = crate::workspace_path::resolve_local_workspace_root_path(path);
                let key = crate::workspace_path::workspace_path_key(&norm);
                crate::workspace_path::find_workspace_by_path_key(&state.store, &key)
                    .await
                    .ok()
                    .flatten()
                    .map(|w| w.id)
            }
            TodoWorkspaceTarget::Unbound => None,
        };
        if let Some(ws_id) = target_ws_id
            && resolve_workspace_execution_mode(state, &ws_id).await.is_sequential_single_window()
        {
            let lock = state.workspace_window_lock(&ws_id).await;
            Some(lock.lock_owned().await)
        } else {
            None
        }
    } else {
        None
    };

    let model_override = if opts.use_mock {
        opts.model_override
    } else {
        match (opts.model_override, todo.preferred_provider) {
            (Some(mut ov), Some(pref)) => {
                if ov.provider.is_none() {
                    ov.provider = Some(pref);
                }
                Some(ov)
            }
            (Some(ov), None) => Some(ov),
            (None, Some(pref)) => Some(OrchestratorModelOverride {
                provider: Some(pref),
                model: None,
                effort: None,
            }),
            (None, None) => None,
        }
    };

    let started_at = Utc::now();
    let _ = state
        .store
        .update_todo(
            &todo.id,
            lokiro_store::TodoUpdatePatch {
                status: Some(lokiro_core::TodoStatus::Running),
                last_error: Some(None),
                executed_at: Some(Some(started_at)),
                completed_at: Some(None),
                ..Default::default()
            },
        )
        .await?;

    let exec_req = TodoExecRequest {
        todo_id: todo.id.clone(),
        title: todo.title.clone(),
        description: todo.description.clone(),
        source: todo.source.clone(),
        workspace_target,
        model_override,
        use_mock: opts.use_mock,
        metadata: todo.metadata.clone(),
    };

    match execute_todo_in_workspace(state, exec_req).await {
        Ok(exec_res) => {
            let final_status = if exec_res.succeeded {
                lokiro_core::TodoStatus::Completed
            } else {
                lokiro_core::TodoStatus::Failed
            };
            let ws_patch = if exec_res.workspace_id != todo.workspace_id {
                Some(exec_res.workspace_id.clone())
            } else {
                None
            };
            let summary_patch = if exec_res.summary.trim().is_empty() {
                None
            } else {
                Some(Some(exec_res.summary.clone()))
            };
            let result_payload = json!({
                "provider": exec_res.provider,
                "transport": exec_res.transport,
                "model": exec_res.model,
                "conversation_id": exec_res.conversation_id,
                "workspace_id": exec_res.workspace_id,
                "workspace_created": exec_res.workspace_created,
                "normalized_root_path": exec_res.normalized_root_path,
                "antigravity_project_id": exec_res.antigravity_project_id,
                "duration_ms": exec_res.duration_ms,
                "succeeded": exec_res.succeeded,
                "raw_output": exec_res.raw_output,
            });
            let updated = state
                .store
                .update_todo(
                    &todo.id,
                    lokiro_store::TodoUpdatePatch {
                        workspace_id: ws_patch,
                        status: Some(final_status),
                        result_summary: summary_patch,
                        result_payload: Some(result_payload),
                        last_error: Some(exec_res.error.clone()),
                        completed_at: Some(Some(Utc::now())),
                        ..Default::default()
                    },
                )
                .await?;
            Ok((updated, exec_res))
        }
        Err(err) => {
            let _ = state
                .store
                .update_todo(
                    &todo.id,
                    lokiro_store::TodoUpdatePatch {
                        status: Some(lokiro_core::TodoStatus::Failed),
                        last_error: Some(Some(err.to_string())),
                        completed_at: Some(Some(Utc::now())),
                        ..Default::default()
                    },
                )
                .await;
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_doc(id: &str, slug: &str, title: &str, content: &str, pinned: bool) -> MasterContextDoc {
        let now = Utc::now();
        MasterContextDoc {
            id: id.to_string(),
            workspace_id: "ws-1".to_string(),
            slug: slug.to_string(),
            title: title.to_string(),
            content: content.to_string(),
            version: 1,
            pinned,
            tags: Vec::new(),
            updated_by: "human_director".to_string(),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn pinned_master_context_filters_sorts_and_excludes_unpinned() {
        let docs = vec![
            mk_doc("d-2", "z-guide", "Z Guide", "Z pinned content", true),
            mk_doc("d-3", "secret-unpinned", "Unpinned", "MUST NOT APPEAR", false),
            mk_doc("d-1", "a-arch", "Architecture", "A pinned content", true),
        ];

        let rendered = render_pinned_master_context_summary(&docs, 1024);
        assert_eq!(rendered.doc_ids, vec!["d-1", "d-2"]);
        assert_eq!(rendered.doc_slugs, vec!["a-arch", "z-guide"]);
        assert!(rendered.rendered.contains("A pinned content"));
        assert!(rendered.rendered.contains("Z pinned content"));
        assert!(!rendered.rendered.contains("MUST NOT APPEAR"));
        assert!(
            rendered.rendered.find("a-arch").unwrap() < rendered.rendered.find("z-guide").unwrap(),
            "pinned docs must be deterministically sorted by slug"
        );
    }

    #[test]
    fn cross_host_unbound_always_gets_standalone_fallback_hint() {
        let mut binding = WorkspaceAntigravityBinding {
            workspace_id: "ws-other".to_string(),
            workspace_name: "other-repo".to_string(),
            normalized_root_path: "/tmp/other-repo".to_string(),
            antigravity_project_id: None,
            host_antigravity_project_id: None,
            host_workspace_root: Some("/tmp/host-repo".to_string()),
            matched_project_id: None,
            matched_project_name: None,
            status: WorkspaceProjectBindingStatus::Unbound,
            warning: Some("Workspace 'other-repo' differs from host working directory.".to_string()),
        };

        ensure_cross_host_standalone_warning(&mut binding, None);
        let warn = binding.warning.as_deref().expect("warning present");
        assert!(
            warn.contains(ANTIGRAVITY_STANDALONE_PROJECT_ID),
            "expected outside-of-project fallback hint, got: {warn}"
        );
    }

    #[test]
    fn conversation_tag_helper_deduplicates_tags() {
        let mut meta = json!({ "conversation_tags": ["workspace:12345678"] });
        ensure_conversation_tag(&mut meta, "todo:abcd1234");
        ensure_conversation_tag(&mut meta, "todo:abcd1234");
        assert_eq!(
            meta["conversation_tags"],
            json!(["workspace:12345678", "todo:abcd1234"])
        );
    }
}
