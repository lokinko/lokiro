use super::*;

fn read_git_head_fast(dir: &Path) -> Option<(bool, Option<String>)> {
    let git_dir = dir.join(".git");
    if !git_dir.is_dir() { return None; }
    let head_raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head_raw.trim();
    if let Some(ref_part) = trimmed.strip_prefix("ref:") {
        let ref_name = ref_part.trim();
        let branch = ref_name.strip_prefix("refs/heads/").map(ToString::to_string);
        if git_dir.join(ref_name).is_file() { return Some((true, branch)); }
        if let Ok(packed) = std::fs::read_to_string(git_dir.join("packed-refs"))
            && packed.lines().any(|l| { let t = l.trim(); !t.is_empty() && !t.starts_with(['#', '^']) && t.split_whitespace().nth(1) == Some(ref_name) })
        { return Some((true, branch)); }
        return None;
    }
    (trimmed.len() >= 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())).then_some((true, None))
}

pub(super) async fn is_git_repo_with_head(dir: &Path) -> bool {
    if !dir.join(".git").exists() { return false; }
    if let Some((has_head, _)) = read_git_head_fast(dir) { return has_head; }
    Command::new(resolve_git_binary()).args(["rev-parse", "--verify", "HEAD"]).current_dir(dir).output().await.map(|o| o.status.success()).unwrap_or(false)
}

pub(super) async fn current_git_branch(dir: &Path) -> Option<String> {
    if let Ok(raw) = std::fs::read_to_string(dir.join(".git").join("HEAD"))
        && let Some(b) = raw.trim().strip_prefix("ref:").and_then(|r| r.trim().strip_prefix("refs/heads/"))
        && !b.is_empty()
    { return Some(b.to_string()); }
    let out = Command::new(resolve_git_binary()).args(["rev-parse", "--abbrev-ref", "HEAD"]).current_dir(dir).output().await.ok()?;
    if !out.status.success() { return None; }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!name.is_empty() && name != "HEAD").then_some(name)
}

pub(super) async fn resolve_git_branch_head_sha(repo_root: &Path, branch: &str) -> Option<String> {
    if let Ok(raw) = tokio::fs::read_to_string(repo_root.join(".git").join("refs").join("heads").join(branch)).await {
        let sha = raw.trim();
        if (sha.len() == 40 || sha.len() == 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) { return Some(sha.to_string()); }
    }
    let out = Command::new(resolve_git_binary()).args(["rev-parse", "--verify", branch]).current_dir(repo_root).output().await.ok()?;
    if !out.status.success() { return None; }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

pub(super) fn is_resumable_transport(t: AgentTransport) -> bool { matches!(t, AgentTransport::CodexExec | AgentTransport::CodexAppServer | AgentTransport::CodexApi | AgentTransport::GeminiApi) }
fn is_single_prompt_batch_transport(t: AgentTransport) -> bool { matches!(t, AgentTransport::AntigravityConversation | AgentTransport::AntigravityCli) }
pub(super) fn shared_conversation_enabled(task: &TaskNode) -> bool { task.metadata.get("shared_conversation").and_then(Value::as_bool).unwrap_or(true) }
fn explicit_shared_batch_enabled(task: &TaskNode) -> bool { task.metadata.get("shared_conversation_mode").and_then(Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("shared_batch")) }

struct Candidate { step: lokiro_core::RunStep, task: TaskNode, binding: ResolvedLiveBinding }
#[derive(Hash, PartialEq, Eq, Clone)]
struct SiblingGroupKey { parent_id: String, provider: AgentProvider, transport: AgentTransport, model: Option<String>, effort: Option<ReasoningEffort> }

fn sort_candidates(items: &mut [Candidate]) { items.sort_by(|a, b| compare_tasks_by_priority(&a.task, &b.task)); }
fn sort_candidate_groups(groups: &mut [(SiblingGroupKey, Vec<Candidate>)]) {
    for (_, items) in groups.iter_mut() { sort_candidates(items); }
    groups.sort_by(|(ka, ia), (kb, ib)| {
        compare_tasks_by_priority(&ia[0].task, &ib[0].task)
            .then_with(|| ka.parent_id.cmp(&kb.parent_id))
            .then_with(|| ka.provider.as_str().cmp(kb.provider.as_str()))
            .then_with(|| ka.transport.as_str().cmp(kb.transport.as_str()))
    });
}

enum LiveDispatchUnit {
    SharedBatch { gkey: SiblingGroupKey, items: Vec<Candidate> },
    ResumableChain { gkey: SiblingGroupKey, items: Vec<Candidate> },
    Individual(Box<Candidate>),
}

impl LiveDispatchUnit {
    fn lead_task(&self) -> &TaskNode {
        match self { Self::SharedBatch { items, .. } | Self::ResumableChain { items, .. } => &items[0].task, Self::Individual(c) => &c.task }
    }
    fn kind_rank(&self) -> u8 {
        match self { Self::SharedBatch { .. } => 0, Self::ResumableChain { .. } => 1, Self::Individual(_) => 2 }
    }
    fn tie_id(&self) -> &str {
        match self { Self::SharedBatch { gkey, .. } | Self::ResumableChain { gkey, .. } => &gkey.parent_id, Self::Individual(c) => &c.task.id }
    }
}

async fn claim_group_in_flight(state: &AppState, run_id: &str, max_parallel: usize, items: Vec<Candidate>) -> Result<Vec<Candidate>, ()> {
    let (mut in_flight, mut batch_extra) = (state.in_flight_steps.lock().await, state.shared_batch_extra_steps.lock().await);
    if AppState::effective_in_flight_slot_count_locked(&in_flight, &batch_extra) >= max_parallel { return Err(()); }
    let mut claimed = Vec::new();
    for item in items {
        let key = (run_id.to_string(), item.step.task_id.clone());
        if in_flight.insert(key.clone()) {
            if !claimed.is_empty() { batch_extra.insert(key); }
            claimed.push(item);
        }
    }
    Ok(claimed)
}

async fn finish_and_report_err(state: &AppState, ws_id: &str, run_id: &str, task_ids: &[&str], err: &LokiroError, label: &str) {
    for &tid in task_ids {
        let fb = format!("live-{}-{}", short_id(run_id), short_id(tid));
        handle_step_execution_error(state, ws_id, run_id, tid, &fb, err, label).await;
    }
}

pub(super) async fn dispatch_live_run(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if run.status != lokiro_core::RunStatus::Running { return Ok(()); }
    let exec_mode = resolve_run_execution_mode(state, &run.workspace_id, run_id).await;
    let is_sequential = exec_mode.is_sequential_single_window();
    if is_sequential
        && (is_run_decomposing(&state.store, run_id).await
            || run_has_merge_or_conflict_blockers(state, &run.workspace_id, run_id).await
            || run_has_pending_dialogue_escalation(state, &run.workspace_id, run_id).await)
    {
        return Ok(());
    }
    let workspace = state.store.get_workspace(&run.workspace_id).await?;
    let workspace_root = Path::new(&workspace.root_path);
    let steps = state.store.list_run_steps(run_id).await?;
    if is_sequential && steps.iter().any(|s| matches!(s.status, TaskStatus::Claimed | TaskStatus::Running)) {
        state.mark_run_throttled(run_id).await;
        return Ok(());
    }
    let decomposing = state.store.get_active_decomposing_task_ids(run_id).await.unwrap_or_default();
    let ready_steps: Vec<_> = steps.into_iter().filter(|s| s.status == TaskStatus::Ready && !decomposing.contains(&s.task_id)).collect();
    if ready_steps.is_empty() { return Ok(()); }

    let run_override = run_model_override(&state.store, run_id).await;
    let mut binding_ctx = LiveBindingDispatchContext::load(state, &workspace.id).await;
    let (mut batch_groups, mut resumable_groups, mut individuals) = (HashMap::<SiblingGroupKey, Vec<Candidate>>::new(), HashMap::<SiblingGroupKey, Vec<Candidate>>::new(), Vec::new());

    for step in ready_steps {
        if state.in_flight_steps.lock().await.contains(&(run_id.to_string(), step.task_id.clone())) { continue; }
        let Ok(task) = state.store.get_task(&step.task_id).await else { continue; };
        let binding = resolve_live_binding_with_context(state, workspace_root, &task, run_override.as_ref(), &mut binding_ctx).await;
        let c = Candidate { step, task, binding };
        if !is_sequential && c.binding.adapter.is_some() && c.task.created_by_type == TaskAuthorType::Agent && shared_conversation_enabled(&c.task) && let Some(ref pid) = c.task.parent_task_id {
            let gkey = SiblingGroupKey { parent_id: pid.clone(), provider: c.binding.provider, transport: c.binding.transport, model: c.binding.model.clone(), effort: c.binding.effort };
            if is_single_prompt_batch_transport(c.binding.transport) && explicit_shared_batch_enabled(&c.task) { batch_groups.entry(gkey).or_default().push(c); continue; }
            if is_resumable_transport(c.binding.transport) && c.task.metadata.get("shared_conversation_mode").and_then(Value::as_str) == Some("serial_resume") {
                resumable_groups.entry(gkey).or_default().push(c); continue;
            }
        }
        individuals.push(c);
    }

    let mut active_batch_groups = Vec::new();
    for (gkey, mut items) in batch_groups {
        if items.len() >= 2 { active_batch_groups.push((gkey, items)); } else if let Some(single) = items.pop() { individuals.push(single); }
    }
    sort_candidate_groups(&mut active_batch_groups);
    let mut ordered_resumable: Vec<(SiblingGroupKey, Vec<Candidate>)> = resumable_groups.into_iter().collect();
    sort_candidate_groups(&mut ordered_resumable);
    sort_candidates(&mut individuals);

    // Merge all dispatch units into a single strict priority queue so P0 tasks deterministically
    // preempt P1/P2/P3 across shared batches, resumable chains, and individual steps.
    let mut dispatch_units: Vec<LiveDispatchUnit> = Vec::with_capacity(active_batch_groups.len() + ordered_resumable.len() + individuals.len());
    for (gkey, items) in active_batch_groups { dispatch_units.push(LiveDispatchUnit::SharedBatch { gkey, items }); }
    for (gkey, items) in ordered_resumable { dispatch_units.push(LiveDispatchUnit::ResumableChain { gkey, items }); }
    for item in individuals { dispatch_units.push(LiveDispatchUnit::Individual(Box::new(item))); }
    dispatch_units.sort_by(|a, b| {
        compare_tasks_by_priority(a.lead_task(), b.lead_task()).then_with(|| a.kind_rank().cmp(&b.kind_rank())).then_with(|| a.tie_id().cmp(b.tie_id()))
    });

    let spawn_individual = |item: Candidate, key: (String, String)| {
        let (st, ws, plan, rid, step, pre) = (state.clone(), workspace.clone(), run.compiled_plan.clone(), run_id.to_string(), item.step, (item.task, item.binding));
        let tid_reg = step.task_id.clone();
        let handle = tokio::spawn(async move {
            let res = execute_live_step_with_session_and_binding(&st, &ws.id, Path::new(&ws.root_path), &rid, &plan, &step.id, &step.task_id, None, Some(pre)).await;
            st.finish_in_flight_steps(std::slice::from_ref(&key)).await;
            if let Err(err) = res { finish_and_report_err(&st, &ws.id, &rid, &[step.task_id.as_str()], &err, "live worker").await; }
        });
        (tid_reg, handle.abort_handle())
    };

    let (max_parallel, mut capacity_throttled) = (if is_sequential { 1 } else { state.max_parallel_steps.max(1) }, false);
    let total_units = dispatch_units.len();
    for unit in dispatch_units {
        match unit {
            LiveDispatchUnit::SharedBatch { gkey, items } => {
                let mut claimed = match claim_group_in_flight(state, run_id, max_parallel, items).await { Ok(c) => c, Err(()) => { capacity_throttled = true; break; } };
                if claimed.is_empty() { continue; }
                state.register_in_flight_run_workspace(run_id, &run.workspace_id).await;
                if claimed.len() == 1 {
                    let single = claimed.pop().unwrap();
                    let key = (run_id.to_string(), single.step.task_id.clone());
                    let (tid, abort_h) = spawn_individual(single, key);
                    state.register_in_flight_step_handle(run_id, &tid, abort_h).await;
                    continue;
                }
                let (st, ws, plan, rid, pid) = (state.clone(), workspace.clone(), run.compiled_plan.clone(), run_id.to_string(), gkey.parent_id);
                let first = claimed.remove(0);
                let binding = first.binding;
                let steps_and_tasks: Vec<_> = std::iter::once((first.step, first.task)).chain(claimed.into_iter().map(|i| (i.step, i.task))).collect();
                let keys: Vec<(String, String)> = steps_and_tasks.iter().map(|(s, _)| (rid.clone(), s.task_id.clone())).collect();
                let reg_keys = keys.clone();
                let handle = tokio::spawn(async move {
                    let res = execute_live_shared_group(&st, &ws.id, Path::new(&ws.root_path), &rid, &plan, &pid, &steps_and_tasks, binding).await;
                    st.finish_in_flight_steps(&keys).await;
                    if let Err(err) = res {
                        let tids: Vec<&str> = steps_and_tasks.iter().map(|(s, _)| s.task_id.as_str()).collect();
                        finish_and_report_err(&st, &ws.id, &rid, &tids, &err, "shared sibling group").await;
                    }
                });
                for (rid, tid) in &reg_keys { state.register_in_flight_step_handle(rid, tid, handle.abort_handle()).await; }
            }
            LiveDispatchUnit::ResumableChain { gkey, items } => {
                let claimed = match claim_group_in_flight(state, run_id, max_parallel, items).await { Ok(c) => c, Err(()) => { capacity_throttled = true; break; } };
                if claimed.is_empty() { continue; }
                state.register_in_flight_run_workspace(run_id, &run.workspace_id).await;
                let (st, ws, plan, rid, pid) = (state.clone(), workspace.clone(), run.compiled_plan.clone(), run_id.to_string(), gkey.parent_id);
                let step_items: Vec<_> = claimed.into_iter().map(|c| (c.step, c.task)).collect();
                let reg_keys: Vec<(String, String)> = step_items.iter().map(|(s, _)| (rid.clone(), s.task_id.clone())).collect();
                let handle = tokio::spawn(async move {
                    let lock = st.workspace_parent_session_lock(&ws.id, Some(&rid), &pid).await;
                    let _guard = lock.lock().await;
                    for (idx, (step, _)) in step_items.iter().enumerate() {
                        st.promote_batch_slot(&rid, &step.task_id).await;
                        let res = execute_live_step_with_session_and_binding(&st, &ws.id, Path::new(&ws.root_path), &rid, &plan, &step.id, &step.task_id, Some(&pid), None).await;
                        let key = (rid.clone(), step.task_id.clone());
                        let next_key = step_items.get(idx + 1).map(|(next_s, _)| (rid.clone(), next_s.task_id.clone()));
                        st.finish_in_flight_step_and_promote_next(key, next_key).await;
                        if let Err(err) = res { finish_and_report_err(&st, &ws.id, &rid, &[step.task_id.as_str()], &err, "resumable sibling").await; }
                    }
                });
                for (rid, tid) in &reg_keys { state.register_in_flight_step_handle(rid, tid, handle.abort_handle()).await; }
            }
            LiveDispatchUnit::Individual(item) => {
                let item = *item;
                let key = (run_id.to_string(), item.step.task_id.clone());
                {
                    let mut inf = state.in_flight_steps.lock().await;
                    if is_sequential {
                        if state.has_in_flight_step_for_run_or_workspace_locked(&inf, run_id, &run.workspace_id).await {
                            capacity_throttled = true;
                            break;
                        }
                    } else {
                        let extra = state.shared_batch_extra_steps.lock().await;
                        if AppState::effective_in_flight_slot_count_locked(&inf, &extra) >= max_parallel {
                            capacity_throttled = true;
                            break;
                        }
                    }
                    if !inf.insert(key.clone()) { continue; }
                }
                state.register_in_flight_run_workspace(run_id, &run.workspace_id).await;
                if is_sequential && total_units > 1 {
                    state.mark_run_throttled(run_id).await;
                }
                let (tid, abort_h) = spawn_individual(item, key);
                state.register_in_flight_step_handle(run_id, &tid, abort_h).await;
                if is_sequential {
                    break;
                }
            }
        }
    }
    if capacity_throttled { state.mark_run_throttled(run_id).await; }
    Ok(())
}

pub(super) struct ResolvedLiveBinding {
    pub(super) provider: AgentProvider, pub(super) transport: AgentTransport, pub(super) model: Option<String>,
    pub(super) effort: Option<ReasoningEffort>, pub(super) telemetry: ModelTelemetrySpec,
    pub(super) adapter: Option<Box<dyn RuntimeAdapter>>, pub(super) fallback_reason: Option<String>,
}

struct LiveBindingDispatchContext { profiles: Vec<lokiro_core::ConnectorProfile>, agy_conv_override: Option<AntigravityConversationAdapter>, mcp_config_written: bool }
impl LiveBindingDispatchContext {
    async fn load(state: &AppState, workspace_id: &str) -> Self {
        Self { profiles: state.store.list_connector_profiles(workspace_id).await.unwrap_or_default(), agy_conv_override: state.antigravity_conversation_override.read().await.clone(), mcp_config_written: false }
    }
}

pub(super) async fn resolve_live_binding(state: &AppState, workspace_id: &str, workspace_root: &Path, task: &TaskNode, override_cfg: Option<&OrchestratorModelOverride>) -> ResolvedLiveBinding {
    let mut ctx = LiveBindingDispatchContext::load(state, workspace_id).await;
    resolve_live_binding_with_context(state, workspace_root, task, override_cfg, &mut ctx).await
}

async fn resolve_live_binding_with_context(
    state: &AppState, workspace_root: &Path, task: &TaskNode, override_cfg: Option<&OrchestratorModelOverride>, ctx: &mut LiveBindingDispatchContext,
) -> ResolvedLiveBinding {
    let profile = if let Some(pid) = task.metadata.get("connector_profile_id").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        match ctx.profiles.iter().find(|p| p.id == pid).cloned() { Some(p) => Some(p), None => state.store.get_connector_profile(pid).await.ok() }
    } else { None };
    let agy_conv = ctx.agy_conv_override.clone().or_else(AntigravityConversationAdapter::from_env);
    let override_provider = override_cfg.and_then(|o| o.provider);
    let mut provider = task.preferred_provider.or_else(|| profile.as_ref().map(|p| p.provider)).or(override_provider).unwrap_or_else(|| {
        if agy_conv.is_some() || AntigravityCliAdapter::default().is_available() { AgentProvider::Antigravity }
        else if find_binary_in_path("codex").is_some() { AgentProvider::Codex } else { AgentProvider::Antigravity }
    });
    let matching_profile = profile.or_else(|| ctx.profiles.iter().find(|p| p.enabled && p.provider == provider).cloned());
    if task.preferred_provider.is_none() && override_provider.is_none() && let Some(ref mp) = matching_profile { provider = mp.provider; }

    let raw_model = clean_non_empty_str(task.metadata.get("model").and_then(Value::as_str))
        .or_else(|| clean_non_empty_str(override_cfg.and_then(|o| o.model.as_deref()))).or_else(|| matching_profile.as_ref().and_then(|p| p.model.clone()));
    let raw_effort = task.metadata.get("effort").and_then(Value::as_str).and_then(|s| s.parse::<ReasoningEffort>().ok())
        .or_else(|| override_cfg.and_then(|o| o.effort)).or_else(|| matching_profile.as_ref().and_then(|p| p.effort));
    let pref_transport = task.metadata.get("runtime_hint").and_then(Value::as_str).and_then(|s| s.trim().parse::<AgentTransport>().ok()).or_else(|| matching_profile.as_ref().map(|p| p.transport));

    let (transport, adapter, fallback_reason): (AgentTransport, Option<Box<dyn RuntimeAdapter>>, Option<String>) = match provider {
        AgentProvider::Antigravity => {
            if !ctx.mcp_config_written { let _ = AntigravityConnector::write_mcp_config(workspace_root, state.http_port).await; ctx.mcp_config_written = true; }
            if pref_transport == Some(AgentTransport::AntigravityCli) && AntigravityCliAdapter::default().is_available() { (AgentTransport::AntigravityCli, Some(Box::new(AntigravityCliAdapter::default())), None) }
            else if let Some(conv) = agy_conv { (AgentTransport::AntigravityConversation, Some(Box::new(conv)), None) }
            else if AntigravityCliAdapter::default().is_available() { (AgentTransport::AntigravityCli, Some(Box::new(AntigravityCliAdapter::default())), None) }
            else { (AgentTransport::McpStreamableHttp, None, Some("Neither official Antigravity ConversationService env (ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN) nor `agy` CLI is available; task remains Ready for manual MCP pull.".into())) }
        }
        AgentProvider::Codex => {
            if pref_transport == Some(AgentTransport::CodexApi) {
                let mut api = CodexApiAdapter::new();
                if let Some(ep) = matching_profile.as_ref().and_then(|p| read_nonempty_json_str(&p.extra_config, "endpoint_url")) { api = api.with_endpoint(ep); }
                (AgentTransport::CodexApi, Some(Box::new(api)), None)
            } else if let Some(codex_bin) = matching_profile
                .as_ref()
                .and_then(|p| {
                    read_nonempty_json_str(&p.extra_config, "codex_bin")
                        .or_else(|| read_nonempty_json_str(&p.extra_config, "binary_path"))
                        .map(|raw| lokiro_runtime::resolve_binary_path(&raw).to_string_lossy().into_owned())
                })
                .or_else(|| find_binary_in_path("codex").map(|p| p.to_string_lossy().into_owned()))
            {
                if pref_transport == Some(AgentTransport::CodexExec) {
                    (AgentTransport::CodexExec, Some(Box::new(CodexExecAdapter::new(codex_bin))), None)
                } else {
                    (AgentTransport::CodexAppServer, Some(Box::new(CodexAppServerAdapter::new(codex_bin))), None)
                }
            } else { (AgentTransport::McpStreamableHttp, None, Some("`codex` binary not found on PATH; task remains Ready for MCP client pull.".into())) }
        }
        AgentProvider::Gemini => {
            let mut api = GeminiApiAdapter::new();
            if let Some(base) = matching_profile.as_ref().and_then(|p| read_nonempty_json_str(&p.extra_config, "base_url")) { api = api.with_base_url(base); }
            (AgentTransport::GeminiApi, Some(Box::new(api)), None)
        }
        AgentProvider::Mock => (AgentTransport::InProcess, Some(Box::new(MockAgentAdapter::default())), None),
        AgentProvider::Claude | AgentProvider::Custom => (AgentTransport::McpStreamableHttp, None, Some(format!("Provider {:?} uses MCP Pull mode; connect your client to http://127.0.0.1:{}/mcp and call task_claim_next.", provider, state.http_port))),
    };
    let telemetry = resolve_model_telemetry(provider, transport, raw_model, raw_effort);
    ResolvedLiveBinding { provider, transport, model: telemetry.effective_model.clone(), effort: telemetry.effort, telemetry, adapter, fallback_reason }
}

async fn resolve_step_mcp_server_url(
    state: &AppState,
    workspace_id: &str,
    task: &TaskNode,
    provider: AgentProvider,
) -> String {
    if let Some(pid) = task
        .metadata
        .get("connector_profile_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Ok(prof) = state.store.get_connector_profile(pid).await
        && let Some(url) = prof.custom_mcp_url.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        return url.to_string();
    }
    if let Ok(profiles) = state.store.list_connector_profiles(workspace_id).await
        && let Some(url) = profiles
            .into_iter()
            .find(|p| p.enabled && p.provider == provider)
            .and_then(|p| p.custom_mcp_url)
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
    {
        return url;
    }
    format!("http://127.0.0.1:{}/mcp", state.http_port)
}

#[allow(clippy::too_many_arguments)]
async fn persist_live_conversation_checkpoint(
    store: &lokiro_store::Store, workspace_id: &str, run_id: Option<&str>, task_ids: &[&str], conversation_id: &str, provider: AgentProvider, transport: AgentTransport, model: Option<&str>,
) {
    let cid = conversation_id.trim();
    if cid.is_empty() { return; }
    let clean_model = clean_non_empty_str(model);
    for &tid in task_ids {
        let key = format!("task:{tid}");
        let mut s = load_workspace_shared_session(store, workspace_id, run_id, &key).await.unwrap_or_else(|| new_shared_session(cid.to_string(), provider, transport, None, vec![tid.to_string()]));
        (s.conversation_id, s.provider, s.transport) = (cid.to_string(), provider, transport);
        if let Some(ref m) = clean_model { s.model = Some(m.clone()); }
        save_workspace_shared_session(store, workspace_id, run_id, &key, &s).await;
        if let Ok(task) = store.get_task(tid).await {
            let same = task.metadata.get("shared_conversation_id").and_then(Value::as_str) == Some(cid)
                && task.metadata.get("shared_conversation_provider").and_then(Value::as_str) == Some(provider.as_str())
                && task.metadata.get("shared_conversation_transport").and_then(Value::as_str) == Some(transport.as_str());
            if !same {
                let mut map = match task.metadata { Value::Object(m) => m, _ => serde_json::Map::new() };
                for (k, v) in [("shared_conversation_id", cid), ("shared_conversation_provider", provider.as_str()), ("shared_conversation_transport", transport.as_str())] { map.insert(k.into(), json!(v)); }
                let _ = store.update_task(tid, TaskUpdatePatch { metadata: Some(Value::Object(map)), expected_version: Some(task.version), ..Default::default() }).await;
            }
        }
    }
}

async fn sync_telemetry_and_jobs(store: &lokiro_store::Store, ctx: &TelemetryRelayContext, agent_ids: &[&str], sync_payload: Option<(ModelTelemetrySpec, Option<String>)>, job_conv: Option<(&str, Option<&str>)>) {
    if let Some((tel, cid)) = sync_payload { for aid in agent_ids { sync_agent_model_telemetry(store, aid, &tel, cid.as_deref()).await; } }
    if let Some((cid, model)) = job_conv { for jid in &ctx.job_ids { let _ = store.update_runtime_job_conversation(jid, cid, model).await; } }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn relay_conversation_state_updates(
    store: &lokiro_store::Store, workspace_id: &str, run_id: Option<&str>, task_ids: &[&str], ctx: &TelemetryRelayContext, agent_ids: &[&str], conversation_id: &str, provider: AgentProvider, model: Option<&str>,
) -> ModelTelemetrySpec {
    let (snap, sync_payload, cid_changed, job_changed) = {
        let mut g = ctx.shared.lock().await;
        let (prev_model, changed) = (g.telemetry.effective_model.clone(), g.conversation_id.as_deref() != Some(conversation_id));
        g.conversation_id = Some(conversation_id.to_string());
        g.telemetry.apply_conversation_state(model);
        let jch = changed || prev_model != g.telemetry.effective_model;
        let sync = ctx.sync_agent_metadata.then(|| g.mark_sync_needed()).flatten();
        (g.telemetry.clone(), sync, changed, jch)
    };
    sync_telemetry_and_jobs(store, ctx, agent_ids, sync_payload, job_changed.then_some((conversation_id, snap.effective_model.as_deref()))).await;
    if cid_changed && !task_ids.is_empty() { persist_live_conversation_checkpoint(store, workspace_id, run_id, task_ids, conversation_id, provider, ctx.transport, snap.effective_model.as_deref()).await; }
    snap
}

async fn relay_completed_updates(store: &lokiro_store::Store, ctx: &TelemetryRelayContext, agent_ids: &[&str], raw_output: Option<&Value>, title_target: Option<(&str, &'static str)>) {
    let (sync_payload, cid_opt, model_opt, job_changed) = {
        let mut g = ctx.shared.lock().await;
        let (prev_cid, prev_model) = (g.conversation_id.clone(), g.telemetry.effective_model.clone());
        if let Some(cid) = raw_output.and_then(|v| read_nonempty_json_str(v, "conversation_id")) { g.conversation_id = Some(cid); }
        g.telemetry.merge_raw_output(raw_output, None);
        let changed = prev_cid != g.conversation_id || prev_model != g.telemetry.effective_model;
        let sync = ctx.sync_agent_metadata.then(|| g.mark_sync_needed()).flatten();
        (sync, g.conversation_id.clone(), g.telemetry.effective_model.clone(), changed)
    };
    sync_telemetry_and_jobs(store, ctx, agent_ids, sync_payload, job_changed.then(|| cid_opt.as_deref().map(|c| (c, model_opt.as_deref()))).flatten()).await;
    if let Some((tid, src)) = title_target && let Some(raw) = raw_output && let Some(cand) = extract_generated_title_from_raw_output(raw) {
        maybe_sync_generated_task_title(store, tid, &cand, src).await;
    }
}

fn is_activity_event(evt: &AdapterEvent) -> bool { matches!(evt, AdapterEvent::Progress { .. } | AdapterEvent::ConversationState { .. } | AdapterEvent::ToolCall { .. } | AdapterEvent::OutputDelta { .. }) }

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_adapter_event_relay(
    store: lokiro_store::Store, workspace_id: String, run_id: Option<String>, task_id: String, agent_id: String, phase: &'static str, telemetry_ctx: TelemetryRelayContext, inherited_from_parent: bool, events_rx: mpsc::Receiver<AdapterEvent>,
) -> JoinHandle<()> {
    spawn_adapter_event_relay_with_state(None, store, workspace_id, run_id, task_id, agent_id, phase, telemetry_ctx, inherited_from_parent, events_rx)
}

#[allow(clippy::too_many_arguments)]
fn spawn_adapter_event_relay_with_state(
    state: Option<AppState>, store: lokiro_store::Store, workspace_id: String, run_id: Option<String>, task_id: String, agent_id: String, phase: &'static str, telemetry_ctx: TelemetryRelayContext, inherited_from_parent: bool, mut events_rx: mpsc::Receiver<AdapterEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (actor, sync_title) = (format!("agent:{agent_id}"), matches!(phase, "decomposing" | "executing"));
        while let Some(evt) = events_rx.recv().await {
            if let (Some(st), Some(rid)) = (state.as_ref(), run_id.as_deref()) && is_activity_event(&evt) { st.touch_in_flight_step(rid, &task_id).await; }
            match evt {
                AdapterEvent::Progress { percent, message, .. } => { let _ = store.report_task_progress(&workspace_id, run_id.as_deref(), &task_id, &agent_id, percent, &message).await; }
                AdapterEvent::ConversationState { conversation_id, provider, model, run_state, summary, .. } => {
                    let ckpt: &[&str] = if phase == "decomposing" { &[] } else { &[task_id.as_str()] };
                    let snap = relay_conversation_state_updates(&store, &workspace_id, run_id.as_deref(), ckpt, &telemetry_ctx, &[agent_id.as_str()], &conversation_id, provider, model.as_deref()).await;
                    let mut payload = with_telemetry_fields(json!({ "phase": phase, "conversation_id": conversation_id, "provider": provider, "transport": telemetry_ctx.transport, "run_state": run_state, "summary": summary }), &snap, None);
                    if inherited_from_parent { payload["inherited_from_parent"] = json!(true); }
                    let _ = store.append_audit_event(&workspace_id, run_id.as_deref(), Some(&task_id), Some(&agent_id), "task.conversation_state", &actor, payload).await;
                    if sync_title && run_state != "RUN_STATE_IDLE" && let Some(ref c) = summary { maybe_sync_generated_task_title(&store, &task_id, c, "conversation_state").await; }
                }
                AdapterEvent::Completed { raw_output, .. } => relay_completed_updates(&store, &telemetry_ctx, &[agent_id.as_str()], raw_output.as_ref(), sync_title.then_some((task_id.as_str(), "conversation_completed"))).await,
                AdapterEvent::ToolCall { tool_name, arguments, .. } => { let _ = store.append_audit_event(&workspace_id, run_id.as_deref(), Some(&task_id), Some(&agent_id), "runtime.tool_call", &actor, json!({ "phase": phase, "tool_name": tool_name, "arguments": arguments })).await; }
                _ => {}
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_shared_group_event_relay(
    store: lokiro_store::Store, workspace_id: String, run_id: String, parent_task_id: String, targets: Vec<(String, String)>, telemetry_ctx: TelemetryRelayContext, events_rx: mpsc::Receiver<AdapterEvent>,
) -> JoinHandle<()> {
    spawn_shared_group_event_relay_with_state(None, store, workspace_id, run_id, parent_task_id, targets, telemetry_ctx, events_rx)
}

#[allow(clippy::too_many_arguments)]
fn spawn_shared_group_event_relay_with_state(
    state: Option<AppState>, store: lokiro_store::Store, workspace_id: String, run_id: String, parent_task_id: String, targets: Vec<(String, String)>, telemetry_ctx: TelemetryRelayContext, mut events_rx: mpsc::Receiver<AdapterEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (sibling_count, agent_ids) = (targets.len(), targets.iter().map(|(_, a)| a.as_str()).collect::<Vec<_>>());
        let mut active_siblings: HashSet<String> = targets.iter().map(|(t, _)| t.clone()).collect();
        while let Some(evt) = events_rx.recv().await {
            if let Some(st) = state.as_ref() && is_activity_event(&evt) {
                for (tid, _) in &targets { if active_siblings.contains(tid) { st.touch_in_flight_step(&run_id, tid).await; } }
            }
            match evt {
                AdapterEvent::Progress { percent, message, .. } => {
                    for (tid, aid) in &targets {
                        if active_siblings.contains(tid) && matches!(store.report_task_progress(&workspace_id, Some(&run_id), tid, aid, percent, &message).await, Err(LokiroError::Conflict(_) | LokiroError::NotFound(_))) {
                            active_siblings.remove(tid);
                        }
                    }
                }
                AdapterEvent::ConversationState { conversation_id, provider, model, run_state, summary, .. } => {
                    let check_active = run_state == "RUN_STATE_RUNNING" || run_state == "starting";
                    let mut active_tids = Vec::new();
                    for (tid, _) in &targets {
                        if !check_active { active_tids.push(tid.clone()); }
                        else if active_siblings.contains(tid) {
                            if is_task_actively_running(&store, tid).await { active_tids.push(tid.clone()); } else { active_siblings.remove(tid); }
                        }
                    }
                    let task_refs: Vec<&str> = active_tids.iter().map(String::as_str).collect();
                    let snap = relay_conversation_state_updates(&store, &workspace_id, Some(&run_id), &task_refs, &telemetry_ctx, &agent_ids, &conversation_id, provider, model.as_deref()).await;
                    for (tid, aid) in &targets {
                        if check_active && !active_tids.iter().any(|a| a == tid) { continue; }
                        let payload = with_telemetry_fields(json!({ "phase": "executing", "conversation_id": conversation_id, "provider": provider, "transport": telemetry_ctx.transport, "run_state": run_state, "summary": summary, "shared_conversation": true, "shared_parent_task_id": parent_task_id, "shared_sibling_count": sibling_count }), &snap, None);
                        let _ = store.append_audit_event(&workspace_id, Some(&run_id), Some(tid), Some(aid), "task.conversation_state", &format!("agent:{aid}"), payload).await;
                    }
                    if run_state != "RUN_STATE_IDLE" && let Some(ref c) = summary { maybe_sync_generated_task_title(&store, &parent_task_id, c, "shared_conversation_state").await; }
                }
                AdapterEvent::Completed { raw_output, .. } => relay_completed_updates(&store, &telemetry_ctx, &agent_ids, raw_output.as_ref(), Some((&parent_task_id, "shared_conversation_completed"))).await,
                AdapterEvent::ToolCall { tool_name, arguments, .. } => {
                    if let Some((tid, aid)) = targets.first() {
                        let _ = store.append_audit_event(&workspace_id, Some(&run_id), Some(tid), Some(aid), "runtime.tool_call", &format!("agent:{aid}"), json!({ "phase": "executing", "tool_name": tool_name, "arguments": arguments, "shared_conversation": true, "shared_parent_task_id": parent_task_id })).await;
                    }
                }
                _ => {}
            }
        }
    })
}

pub(super) async fn checkpoint_or_cleanup_worktree(state: &AppState, item: &PendingWorktreeMerge, task_title: &str, reason: &str) -> bool {
    let wt_exists = item.worktree.worktree_path.exists() && item.worktree.worktree_path.join(".git").exists();
    let has_progress = if wt_exists {
        let (diff_opt, has_commits) = commit_worktree_and_check_ahead(state, &item.worktree, &item.target_branch, &item.task_id, &format!("checkpoint: {task_title} ({reason})")).await;
        has_commits || diff_opt.is_some()
    } else { state.worktree_mgr.has_commits_ahead(&item.worktree.repo_root, &item.worktree.branch, &item.target_branch).await };
    if has_progress {
        let _ = persist_pending_worktree_merge(&state.store, item).await;
        if let Ok(run) = state.store.get_run(&item.run_id).await {
            let _ = state.store.append_audit_event(&run.workspace_id, Some(&item.run_id), Some(&item.task_id), None, "worktree.checkpoint_preserved", "system", json!({ "branch": item.worktree.branch, "worktree_path": item.worktree.worktree_path.to_string_lossy(), "reason": reason })).await;
        }
        true
    } else {
        let _ = take_pending_worktree_merge_item(&state.store, &item.run_id, &item.task_id).await;
        let _ = cleanup_worktree_only(state, item).await;
        false
    }
}

pub(crate) async fn cleanup_worktree_checkpoints_for_tasks(state: &AppState, task_ids: &[String]) {
    for tid in task_ids {
        for rec in state.store.take_pending_worktree_merges_for_task(tid).await.unwrap_or_default() {
            let _ = cleanup_worktree_only(state, &record_to_pending_merge(rec)).await;
        }
    }
}

pub(super) async fn provision_step_worktree(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, task: &TaskNode, agent_id: &str,
) -> LokiroResult<(PathBuf, Option<(WorktreeInfo, String)>)> {
    if task.isolation_mode != IsolationMode::GitWorktree || !is_git_repo_with_head(workspace_root).await {
        return Ok((workspace_root.to_path_buf(), None));
    }
    if let Some(pending) = take_pending_worktree_merge_item(&state.store, run_id, &task.id).await && pending.worktree.worktree_path.exists() {
        let _ = persist_pending_worktree_merge(&state.store, &pending).await;
        let dir = pending.worktree.worktree_path.clone();
        return Ok((dir, Some((pending.worktree, pending.target_branch))));
    }

    let (run_short, task_short) = (short_id(run_id), short_id(&task.id));
    let existing_wt_path = workspace_root.join(".lokiro").join("worktrees").join(&run_short).join(&task_short);
    if existing_wt_path.join(".git").exists() {
        let tb = current_git_branch(workspace_root).await.unwrap_or_else(|| "main".into());
        let wt = WorktreeInfo { repo_root: workspace_root.to_path_buf(), worktree_path: existing_wt_path.clone(), branch: format!("lokiro/{run_short}/{task_short}"), base_ref: tb.clone() };
        let _ = state.store.update_run_step_worktree(run_id, &task.id, &existing_wt_path.to_string_lossy()).await;
        let _ = persist_pending_worktree_merge(&state.store, &PendingWorktreeMerge { worktree: wt.clone(), target_branch: tb.clone(), run_id: run_id.to_string(), task_id: task.id.clone() }).await;
        return Ok((existing_wt_path, Some((wt, tb))));
    }

    let prior_opt = state.store.find_latest_pending_worktree_for_task(&task.id).await.ok().flatten();
    enum ProvisionAction { ReuseExisting, CreatedFresh, Resumed { prior_run_id: String, prior_branch: String, take_prior_record: bool, require_step_update: bool } }

    // Narrow `repo_lock` strictly to shared `.git` worktree metadata mutations.
    let (wt_info, target_branch, action) = {
        let lock = state.repo_lock(workspace_root.to_path_buf()).await;
        let _guard = lock.lock().await;
        let tb = current_git_branch(workspace_root).await.unwrap_or_else(|| "main".into());
        if existing_wt_path.join(".git").exists() {
            (WorktreeInfo { repo_root: workspace_root.to_path_buf(), worktree_path: existing_wt_path.clone(), branch: format!("lokiro/{run_short}/{task_short}"), base_ref: tb.clone() }, tb, ProvisionAction::ReuseExisting)
        } else {
            let mut resolved = None;
            if let Some(prior) = prior_opt {
                let prior_wt_path = PathBuf::from(&prior.worktree_path);
                if prior.run_id == run_id {
                    if prior_wt_path.exists() && prior_wt_path.join(".git").exists() {
                        let _ = state.worktree_mgr.checkpoint_worktree_changes(&prior_wt_path, &format!("lokiro(checkpoint): preserve prior edits for {}", short_id(&task.id))).await;
                    }
                    if resolve_git_branch_head_sha(workspace_root, &prior.branch).await.is_some() {
                        let _ = Command::new(resolve_git_binary()).args(["worktree", "prune"]).current_dir(workspace_root).output().await;
                        if let Some(p) = existing_wt_path.parent() { let _ = tokio::fs::create_dir_all(p).await; }
                        let wt_str = existing_wt_path.to_string_lossy().replace('\\', "/");
                        let created = match Command::new(resolve_git_binary()).args(["worktree", "add", &wt_str, &prior.branch]).current_dir(workspace_root).output().await {
                            Ok(o) if o.status.success() => Ok(WorktreeInfo { repo_root: workspace_root.to_path_buf(), worktree_path: existing_wt_path.clone(), branch: prior.branch.clone(), base_ref: tb.clone() }),
                            _ => state.worktree_mgr.create_worktree(workspace_root, run_id, &task.id, Some(&prior.branch)).await,
                        };
                        if let Ok(wt) = created { resolved = Some((wt, ProvisionAction::Resumed { prior_run_id: prior.run_id, prior_branch: prior.branch, take_prior_record: false, require_step_update: false })); }
                    }
                } else if let Ok((wt, resumed)) = state.worktree_mgr.adopt_or_create_worktree(workspace_root, run_id, &task.id, Some(&prior_wt_path), Some(&prior.branch), Some(&tb)).await {
                    if resumed && prior_wt_path != wt.worktree_path { let _ = state.worktree_mgr.cleanup_worktree(workspace_root, &prior_wt_path, Some(&prior.branch)).await; }
                    let act = if resumed { ProvisionAction::Resumed { prior_run_id: prior.run_id, prior_branch: prior.branch, take_prior_record: true, require_step_update: true } } else { ProvisionAction::CreatedFresh };
                    resolved = Some((wt, act));
                }
            }
            match resolved { Some((wt, act)) => (wt, tb, act), None => (state.worktree_mgr.create_worktree(workspace_root, run_id, &task.id, None).await?, tb, ProvisionAction::CreatedFresh) }
        }
    };

    let wt_str = wt_info.worktree_path.to_string_lossy().to_string();
    let upd = state.store.update_run_step_worktree(run_id, &task.id, &wt_str).await;
    if matches!(action, ProvisionAction::CreatedFresh | ProvisionAction::Resumed { require_step_update: true, .. }) { upd?; }
    let _ = persist_pending_worktree_merge(&state.store, &PendingWorktreeMerge { worktree: wt_info.clone(), target_branch: target_branch.clone(), run_id: run_id.to_string(), task_id: task.id.clone() }).await;

    let created_payload = match action {
        ProvisionAction::ReuseExisting => None,
        ProvisionAction::CreatedFresh => Some(json!({ "branch": wt_info.branch, "worktree_path": wt_str })),
        ProvisionAction::Resumed { prior_run_id, prior_branch, take_prior_record, .. } => {
            if take_prior_record { let _ = state.store.take_pending_worktree_merge(&prior_run_id, &task.id).await; }
            Some(json!({ "branch": wt_info.branch, "worktree_path": wt_str, "resumed_from_prior": true, "prior_run_id": prior_run_id, "prior_branch": prior_branch }))
        }
    };
    if let Some(payload) = created_payload {
        let _ = state.store.append_audit_event(workspace_id, Some(run_id), Some(&task.id), Some(agent_id), "worktree.created", &format!("agent:{agent_id}"), payload).await;
    }
    let dir = wt_info.worktree_path.clone();
    Ok((dir, Some((wt_info, target_branch))))
}

async fn release_and_reconcile_task_leases(state: &AppState, workspace_id: &str, task_id: &str) {
    let _ = state.lease_mgr.release_for_task(task_id);
    state.reconcile_workspace_leases(workspace_id).await;
}

async fn resolve_step_commit(state: &AppState, wt: &WorktreeInfo, tb: &str, task: &TaskNode, precomputed: &mut Option<(Option<String>, bool)>) -> (Option<String>, bool) {
    match precomputed.take() { Some(r) => r, None => commit_worktree_and_check_ahead(state, wt, tb, &task.id, &task.title).await }
}

#[allow(clippy::too_many_arguments)]
async fn settle_done_worktree_and_advance(
    state: &AppState, workspace_id: &str, run_id: &str, task_id: &str, agent_id: &str, pending: Option<PendingWorktreeMerge>, has_commits: bool, log_label: &str,
) -> LokiroResult<()> {
    if let Some(p) = pending {
        if has_commits {
            let item = peek_pending_worktree_merge_item(&state.store, run_id, task_id).await.unwrap_or(p);
            if matches!(finalize_pending_merge_checked(state, workspace_id, &item, Some(agent_id), None, None, Some(log_label)).await?, MergeFinalization::Merged { .. }) {
                let _ = take_pending_worktree_merge_item(&state.store, run_id, task_id).await;
                advance_and_dispatch_run(state, workspace_id, run_id).await;
            }
            return Ok(());
        }
        let _ = cleanup_worktree_only(state, &p).await;
    }
    advance_and_dispatch_run(state, workspace_id, run_id).await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn reconcile_task_outcome(
    state: &AppState, workspace_id: &str, run_id: &str, compiled_plan: &CompiledPlan, task: &TaskNode, agent_id: &str, outcome_summary: &str, worktree_pair: Option<(WorktreeInfo, String)>,
) -> LokiroResult<()> {
    reconcile_task_outcome_with_precomputed_commit(state, workspace_id, run_id, compiled_plan, task, agent_id, outcome_summary, worktree_pair, None).await
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_task_outcome_with_precomputed_commit(
    state: &AppState, workspace_id: &str, run_id: &str, compiled_plan: &CompiledPlan, task: &TaskNode, agent_id: &str, outcome_summary: &str, worktree_pair: Option<(WorktreeInfo, String)>,
    mut precomputed: Option<(Option<String>, bool)>,
) -> LokiroResult<()> {
    let task_id = task.id.as_str();
    let current_task = state.store.get_task(task_id).await?;
    let mk_pending = |wt: WorktreeInfo, tb: String| PendingWorktreeMerge { worktree: wt, target_branch: tb, run_id: run_id.to_string(), task_id: task_id.to_string() };

    match current_task.status {
        TaskStatus::Claimed | TaskStatus::Running => {
            let (diff_summary, has_commits) = match worktree_pair.as_ref() { Some((wt, tb)) => resolve_step_commit(state, wt, tb, task, &mut precomputed).await, None => (None, false) };
            let requires_approval = compiled_plan.human_confirm_task_ids.iter().any(|id| id == task_id) || matches!(task.approval_policy, ApprovalPolicy::OnComplete | ApprovalPolicy::Always);
            let pending_item = worktree_pair.map(|(wt, tb)| mk_pending(wt, tb));
            if !requires_approval {
                let mut hold_advancement = false;
                if let Some(pending) = pending_item {
                    if has_commits {
                        let item = peek_pending_worktree_merge_item(&state.store, run_id, task_id).await.unwrap_or(pending);
                        match finalize_pending_merge_checked(state, workspace_id, &item, Some(agent_id), None, None, Some("worktree merge failed")).await? {
                            MergeFinalization::Merged { .. } => { let _ = take_pending_worktree_merge_item(&state.store, run_id, task_id).await; }
                            MergeFinalization::Escalated { .. } => hold_advancement = true,
                        }
                    } else { let _ = cleanup_worktree_only(state, &pending).await; }
                }
                let handoff = state.store.submit_task_handoff(workspace_id, Some(run_id), task_id, agent_id, outcome_summary, diff_summary.as_deref(), false).await?;
                release_and_reconcile_task_leases(state, workspace_id, task_id).await;
                if !hold_advancement {
                    if handoff.task_status == TaskStatus::Done { advance_and_dispatch_run(state, workspace_id, run_id).await; }
                    else { advance_run_for_in_review_task(state, workspace_id, run_id, task_id).await; }
                }
            } else {
                if has_commits && let Some(ref item) = pending_item { let _ = persist_pending_worktree_merge(&state.store, item).await; }
                else if !has_commits && pending_item.is_some() { let _ = take_pending_worktree_merge_item(&state.store, run_id, task_id).await; }
                let handoff = match state.store.submit_task_handoff(workspace_id, Some(run_id), task_id, agent_id, outcome_summary, diff_summary.as_deref(), true).await {
                    Ok(h) => h,
                    Err(err) => { if has_commits && pending_item.is_some() { let _ = take_pending_worktree_merge_item(&state.store, run_id, task_id).await; } return Err(err); }
                };
                release_and_reconcile_task_leases(state, workspace_id, task_id).await;
                if handoff.task_status == TaskStatus::InReview {
                    if !has_commits && let Some(p) = pending_item { let _ = cleanup_worktree_only(state, &p).await; }
                    advance_run_for_in_review_task(state, workspace_id, run_id, task_id).await;
                } else {
                    settle_done_worktree_and_advance(state, workspace_id, run_id, task_id, agent_id, pending_item, has_commits, "worktree merge failed").await?;
                }
            }
        }
        TaskStatus::Done => {
            release_and_reconcile_task_leases(state, workspace_id, task_id).await;
            let (pending, has_commits) = match worktree_pair {
                Some((wt, tb)) => { let (_, hc) = resolve_step_commit(state, &wt, &tb, task, &mut precomputed).await; (Some(mk_pending(wt, tb)), hc) }
                None => (None, false),
            };
            settle_done_worktree_and_advance(state, workspace_id, run_id, task_id, agent_id, pending, has_commits, "self-handoff worktree merge failed").await?;
        }
        TaskStatus::InReview => {
            release_and_reconcile_task_leases(state, workspace_id, task_id).await;
            if let Some((wt, tb)) = worktree_pair {
                let (_, has_commits) = resolve_step_commit(state, &wt, &tb, task, &mut precomputed).await;
                let pending = mk_pending(wt, tb);
                if has_commits {
                    let _ = persist_pending_worktree_merge(&state.store, &pending).await;
                    if state.store.get_task(task_id).await.is_ok_and(|t| t.status == TaskStatus::Done)
                        && let Some(item) = peek_pending_worktree_merge_item(&state.store, run_id, task_id).await
                    {
                        if matches!(finalize_pending_merge_checked(state, workspace_id, &item, Some(agent_id), None, None, Some("late-approval self-handoff worktree merge failed")).await?, MergeFinalization::Merged { .. }) {
                            advance_and_dispatch_run(state, workspace_id, run_id).await;
                        }
                        return Ok(());
                    }
                } else { let _ = cleanup_worktree_only(state, &pending).await; }
            }
            advance_run_for_in_review_task(state, workspace_id, run_id, task_id).await;
        }
        TaskStatus::Failed | TaskStatus::Ready | TaskStatus::Backlog | TaskStatus::Blocked | TaskStatus::Cancelled => {
            if let Some((wt, tb)) = worktree_pair { let _ = checkpoint_or_cleanup_worktree(state, &mk_pending(wt, tb), &task.title, "step_interrupted").await; }
        }
    }
    Ok(())
}

pub(super) async fn merge_task_metadata(state: &AppState, task_id: &str, patch_entries: &[(&str, Value)]) {
    let Ok(task) = state.store.get_task(task_id).await else { return; };
    let mut map = match task.metadata { Value::Object(m) => m, _ => serde_json::Map::new() };
    for (k, v) in patch_entries { map.insert((*k).to_string(), v.clone()); }
    let _ = state.store.update_task(task_id, TaskUpdatePatch { metadata: Some(Value::Object(map)), expected_version: Some(task.version), ..Default::default() }).await;
}

#[allow(clippy::too_many_arguments)]
async fn emit_step_dispatched(state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, task_id: &str, agent_id: &str, telemetry: &ModelTelemetrySpec, extra: Value) {
    let mut payload = with_telemetry_fields(extra, telemetry, None);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("workspace_id".into(), json!(workspace_id));
        obj.insert("workspace_root".into(), json!(crate::workspace_path::normalize_workspace_root_path(&workspace_root.to_string_lossy())));
    }
    let _ = state.store.append_audit_event(workspace_id, Some(run_id), Some(task_id), Some(agent_id), "orchestrator.step_dispatched", "system", payload).await;
}

async fn register_and_claim_live_worker(
    state: &AppState, workspace_id: &str, run_id: &str, task: &TaskNode, binding: &ResolvedLiveBinding, shared_parent: Option<&str>,
) -> LokiroResult<String> {
    let agent_id = format!("live-{}-{}-{}", binding.provider.as_str(), short_id(run_id), short_id(&task.id));
    let caps = task.metadata.get("role_tag").and_then(Value::as_str).map(|r| vec![r.to_string()]).unwrap_or_default();
    let (name, base_meta) = match shared_parent {
        Some(pid) => (format!("{} Shared Worker ({})", binding.provider.as_str(), task.title), json!({ "shared_conversation": true, "shared_parent_task_id": pid })),
        None => (format!("{} Worker ({})", binding.provider.as_str(), task.title), json!({})),
    };
    state.store.register_agent(new_agent_info(agent_id.clone(), workspace_id, name, binding.provider, binding.transport, caps, with_telemetry_fields(base_meta, &binding.telemetry, None))).await?;
    state.track_leases(&state.store.claim_task_atomic(workspace_id, Some(run_id), &task.id, &agent_id, Some(600)).await?.leases);
    Ok(agent_id)
}

fn make_bound_runtime_job(workspace_id: &str, run_id: &str, task_id: &str, kind: RuntimeJobKind, binding: &ResolvedLiveBinding, agent_id: &str, payload: Value) -> RuntimeJob {
    let mut rec = new_runtime_job(workspace_id, Some(run_id), task_id, kind, RuntimeJobStatus::Running, payload);
    (rec.provider, rec.transport, rec.agent_id, rec.model, rec.effort) = (Some(binding.provider), Some(binding.transport), Some(agent_id.to_string()), binding.telemetry.effective_model.clone(), binding.effort);
    rec
}

pub(super) struct ResolvedStepSession {
    pub(super) compatible_session: Option<SharedConversationSession>,
    pub(super) session_continuation: Option<SessionContinuation>,
    pub(super) session_strategy: &'static str,
    pub(super) lock_key: Option<String>,
    pub(super) session_key: Option<String>,
}

/// Resolves the conversation session and continuation strategy for a live step.
///
/// - In [`ExecutionMode::SequentialSingleWindow`], every phase (decompose -> leaf #1 -> leaf #2 ->
///   parent roll-up -> clarification turns) shares the unified single-window key `window:run:{run_id}`
///   (with workspace continuity fallback `window:ws:{workspace_id}`) and ALWAYS uses
///   [`SessionContinuation::Resume`] (never `Fork`).
/// - In [`ExecutionMode::Parallel`], preserves the legacy 4-tier task/serial/fork/rollup resolution.
#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_step_session(
    state: &AppState, workspace_id: &str, run_id: &str, task: &TaskNode, binding: &ResolvedLiveBinding, session_parent_override: Option<&str>, exec_mode: ExecutionMode,
) -> ResolvedStepSession {
    let task_session_key = format!("task:{}", task.id);
    let is_compatible_resumable = |s: &SharedConversationSession| -> bool {
        s.provider == binding.provider && is_resumable_transport(s.transport) && s.transport == binding.transport
    };
    let is_compatible_single_window = |s: &SharedConversationSession| -> bool {
        if binding.transport == AgentTransport::AntigravityConversation {
            s.provider == AgentProvider::Antigravity && s.transport == AgentTransport::AntigravityConversation
        } else {
            is_compatible_resumable(s)
        }
    };
    let load_compatible_meta_session = || -> Option<SharedConversationSession> {
        let meta_conv_id = read_nonempty_json_str(&task.metadata, "single_window_conversation_id")
            .or_else(|| read_nonempty_json_str(&task.metadata, "shared_conversation_id"))
            .or_else(|| read_nonempty_json_str(&task.metadata, "parent_conversation_id"))?;
        if !task.metadata.get("shared_conversation_provider").and_then(Value::as_str).is_none_or(|p| p == binding.provider.as_str())
            || !task.metadata.get("shared_conversation_transport").and_then(Value::as_str).is_none_or(|t| t == binding.transport.as_str())
        { return None; }
        Some(new_shared_session(meta_conv_id, binding.provider, binding.transport, binding.model.clone(), Vec::new()))
    };
    let load_latest_job_session = || async {
        let job = state.store.find_latest_runtime_job_for_task(workspace_id, &task.id, Some(RuntimeJobKind::Step)).await.ok().flatten()?;
        let cid = clean_non_empty_str(job.conversation_id.as_deref())?;
        if !job.provider.is_none_or(|p| p == binding.provider) || !job.transport.is_none_or(|t| t == binding.transport) { return None; }
        Some(new_shared_session(cid, binding.provider, binding.transport, job.model.or_else(|| binding.model.clone()), vec![task.id.clone()]))
    };

    if exec_mode.is_sequential_single_window() {
        let window_run_key = single_window_run_session_key(run_id);
        let window_ws_lock_key = single_window_workspace_session_key(workspace_id);
        if is_resumable_transport(binding.transport) || binding.transport == AgentTransport::AntigravityConversation {
            let loaded = match load_single_window_session(&state.store, workspace_id, run_id).await.filter(is_compatible_single_window) {
                Some(s) => Some(s),
                None => load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task_session_key).await.filter(is_compatible_single_window),
            };
            let loaded = loaded.or_else(|| load_compatible_meta_session().filter(is_compatible_single_window));
            let loaded = match loaded {
                Some(s) => Some(s),
                None => load_latest_job_session().await.filter(is_compatible_single_window),
            };
            if let Some(sess) = loaded {
                return ResolvedStepSession {
                    session_continuation: Some(SessionContinuation::Resume { session_id: sess.conversation_id.clone() }),
                    compatible_session: Some(sess), session_strategy: "single_window_resume", lock_key: Some(window_ws_lock_key), session_key: Some(window_run_key),
                };
            }
        }
        return ResolvedStepSession {
            compatible_session: None, session_continuation: None, session_strategy: "single_window_init", lock_key: Some(window_ws_lock_key), session_key: Some(window_run_key),
        };
    }

    let mut out = ResolvedStepSession { compatible_session: None, session_continuation: None, session_strategy: "fresh_shared_prefix", lock_key: None, session_key: None };
    if !shared_conversation_enabled(task) { return out; }
    let mut set_sess = |s: SharedConversationSession, fork: bool, strat: &'static str, lock: Option<String>, skey: String| {
        out.session_continuation = Some(if fork { SessionContinuation::Fork { session_id: s.conversation_id.clone() } } else { SessionContinuation::Resume { session_id: s.conversation_id.clone() } });
        (out.compatible_session, out.session_strategy, out.lock_key, out.session_key) = (Some(s), strat, lock, Some(skey));
    };

    if binding.transport == AgentTransport::AntigravityConversation {
        let prior = match load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task_session_key).await.filter(|s| s.provider == AgentProvider::Antigravity && s.transport == AgentTransport::AntigravityConversation) {
            Some(s) => Some(s),
            None => load_latest_job_session().await,
        };
        if let Some(s) = prior { set_sess(s, false, "task_resume", None, task_session_key); }
    } else if is_resumable_transport(binding.transport) {
        let own = match load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task_session_key).await.filter(is_compatible_resumable) {
            Some(s) => Some(s),
            None => load_latest_job_session().await.filter(is_compatible_resumable),
        };
        if let Some(s) = own { set_sess(s, false, "task_resume", Some(task_session_key.clone()), task_session_key); }
        else if let Some(pid) = session_parent_override {
            if let Some(s) = load_workspace_shared_session(&state.store, workspace_id, Some(run_id), pid).await.or_else(load_compatible_meta_session).filter(is_compatible_resumable) { set_sess(s, false, "serial_sibling_resume", None, pid.to_string()); }
        } else if task.created_by_type == TaskAuthorType::Agent {
            if let Some(ref pid) = task.parent_task_id && let Some(s) = load_workspace_shared_session(&state.store, workspace_id, Some(run_id), pid).await.or_else(load_compatible_meta_session).filter(is_compatible_resumable) { set_sess(s, true, "parent_fork", None, pid.clone()); }
        } else if let Some(s) = load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task.id).await.or_else(load_compatible_meta_session).filter(is_compatible_resumable) {
            set_sess(s, false, "parent_rollup_resume", Some(task.id.clone()), task.id.clone());
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn execute_live_step_with_session_and_binding(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, compiled_plan: &CompiledPlan, step_id: &str, task_id: &str, session_parent_override: Option<&str>,
    pre_resolved: Option<(TaskNode, ResolvedLiveBinding)>,
) -> LokiroResult<()> {
    let (task, binding) = match pre_resolved {
        Some(pair) => pair,
        None => {
            let task = state.store.get_task(task_id).await?;
            let run_override = run_model_override(&state.store, run_id).await;
            let binding = resolve_live_binding(state, workspace_id, workspace_root, &task, run_override.as_ref()).await;
            (task, binding)
        }
    };
    let Some(adapter) = binding.adapter.as_ref() else {
        let _ = state.store.append_audit_event(workspace_id, Some(run_id), Some(task_id), None, "orchestrator.awaiting_mcp_agent", "system", json!({ "provider": binding.provider, "transport": binding.transport, "reason": binding.fallback_reason, "mcp_url": format!("http://127.0.0.1:{}/mcp", state.http_port) })).await;
        return Ok(());
    };

    let exec_mode = resolve_run_execution_mode(state, workspace_id, run_id).await;
    let is_sequential = exec_mode.is_sequential_single_window();
    let task_session_key = format!("task:{}", task.id);

    let ResolvedStepSession {
        mut compatible_session,
        mut session_continuation,
        session_strategy,
        lock_key,
        session_key,
    } = resolve_step_session(state, workspace_id, run_id, &task, &binding, session_parent_override, exec_mode).await;

    let _session_guard = if session_parent_override.is_none() && let Some(ref lk) = lock_key {
        Some(state.workspace_parent_session_lock(workspace_id, Some(run_id), lk).await.lock_owned().await)
    } else { None };

    let inherited_from_parent = session_continuation.is_some();
    let agent_id = register_and_claim_live_worker(state, workspace_id, run_id, &task, &binding, None).await?;
    let (is_parent_rollup, child_task_ids) = if is_known_leaf_in_plan(compiled_plan, &task.id) { (false, Vec::new()) } else {
        let all_tasks = state.store.list_tasks(workspace_id, None).await.unwrap_or_default();
        let is_rollup = is_parent_rollup_task(compiled_plan, &task, &all_tasks);
        (is_rollup, if is_rollup { collect_rollup_child_task_ids(compiled_plan, &task, &all_tasks) } else { Vec::new() })
    };
    let (step_phase, step_role) = if is_parent_rollup { ("optimizing", "parent_rollup") } else { ("executing", "leaf") };

    let job_payload = json!({ "step_id": step_id, "session_key": session_key, "phase": step_phase, "step_role": step_role, "child_task_ids": child_task_ids, "session_strategy": session_strategy, "execution_mode": exec_mode });
    let step_job = state.store.create_runtime_job(make_bound_runtime_job(workspace_id, run_id, task_id, RuntimeJobKind::Step, &binding, &agent_id, job_payload)).await?;
    let (working_dir, worktree_pair) = match provision_step_worktree(state, workspace_id, workspace_root, run_id, &task, &agent_id).await {
        Ok(res) => res,
        Err(err) => { let _ = state.store.finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await; return Err(err); }
    };
    let prompt_bundle = build_live_task_prompt_parts(state, workspace_id, workspace_root, run_id, &agent_id, &task, compiled_plan, &working_dir, compatible_session.as_ref()).await;

    emit_step_dispatched(state, workspace_id, workspace_root, run_id, task_id, &agent_id, &binding.telemetry, json!({
        "provider": binding.provider, "transport": binding.transport, "agent_id": agent_id, "phase": step_phase, "step_role": step_role, "child_task_ids": child_task_ids,
        "inherited_from_parent": inherited_from_parent, "session_strategy": session_strategy, "execution_mode": exec_mode, "prefix_sha256": prompt_bundle.prefix_sha256,
        "parent_session_id": session_continuation.as_ref().map(|c| match c { SessionContinuation::Resume { session_id } | SessionContinuation::Fork { session_id } => session_id.as_str() }),
    })).await;
    let _ = state.store.report_task_progress(workspace_id, Some(run_id), task_id, &agent_id, Some(5), if is_parent_rollup { "Parent rollup optimization started" } else { "Worker started execution" }).await;

    let step_mcp_server_url = resolve_step_mcp_server_url(state, workspace_id, &task, binding.provider).await;
    let cache_key = Some(lokiro_core::derive_prompt_cache_key(workspace_id, &prompt_bundle.prefix_sha256));

    let session_rounds = compatible_session.as_ref().and_then(|s| s.clarification_rounds_by_task.get(&task.id).copied()).unwrap_or(0) as usize;
    let meta_rounds = task.metadata.get("dialogue_clarification_rounds").and_then(Value::as_u64).unwrap_or(0) as usize;
    let mut clarification_round = session_rounds.max(meta_rounds);
    let mut pending_clarification_reply: Option<String> = None;
    let mut is_first_turn = true;
    let final_outcome: lokiro_runtime::ExecutionOutcome;

    loop {
        let (effective_prompt, effective_sys_prompt, conversation_history) = if let Some(ref reply) = pending_clarification_reply {
            let clarify_delta = format!(
                "## Clarification Reply (Same Window — Round {clarification_round}/{MAX_CLARIFICATION_ROUNDS})\n\
                 Task `{task_id}` ('{title}')\n\
                 {reply}\n\n\
                 Continue executing task `{task_id}` inside `{workdir}` autonomously and call `task_submit_handoff` once verified.",
                title = task.title, workdir = working_dir.display(),
            );
            let hist = match binding.transport {
                AgentTransport::CodexApi | AgentTransport::GeminiApi => {
                    compatible_session.as_ref().map(|s| s.turns.clone()).unwrap_or_default()
                }
                AgentTransport::AntigravityConversation => {
                    compatible_session.as_ref().map(|s| sanitize_antigravity_fallback_history(&s.turns)).unwrap_or_default()
                }
                _ => Vec::new(),
            };
            (clarify_delta, Some(prompt_bundle.effective_system_prefix.clone()), hist)
        } else {
            match binding.transport {
                AgentTransport::CodexApi | AgentTransport::GeminiApi => (
                    prompt_bundle.delta_prompt.clone(),
                    Some(prompt_bundle.effective_system_prefix.clone()),
                    compatible_session.as_ref().map(|s| s.turns.clone()).unwrap_or_default(),
                ),
                AgentTransport::AntigravityConversation => (
                    prompt_bundle.delta_prompt.clone(),
                    Some(prompt_bundle.effective_system_prefix.clone()),
                    if is_sequential {
                        compatible_session.as_ref().map(|s| sanitize_antigravity_fallback_history(&s.turns)).unwrap_or_default()
                    } else { Vec::new() },
                ),
                AgentTransport::CodexExec | AgentTransport::CodexAppServer => (
                    if session_continuation.is_some() { prompt_bundle.delta_prompt.clone() } else { prompt_bundle.full_prompt.clone() },
                    Some(prompt_bundle.effective_system_prefix.clone()),
                    Vec::new(),
                ),
                _ => (prompt_bundle.full_prompt.clone(), None, Vec::new()),
            }
        };

        let mut exec_metadata = task.metadata.clone();
        let resolved_ws_root = enrich_workspace_exec_metadata(state, &mut exec_metadata, workspace_id, workspace_root).await;
        let previous_working_dir = if is_sequential
            && let Some(prev_tid) = compatible_session
                .as_ref()
                .and_then(|s| s.window_task_sequence.last())
                .filter(|prev| prev.as_str() != task_id)
            && let Ok(steps) = state.store.list_run_steps(run_id).await
        {
            steps
                .into_iter()
                .find(|s| s.task_id == *prev_tid)
                .and_then(|s| s.worktree_path)
                .filter(|p| !p.trim().is_empty() && Path::new(p) != working_dir.as_path())
        } else {
            None
        };
        if let Some(obj) = exec_metadata.as_object_mut() {
            obj.insert("fallback_full_prompt".into(), json!(prompt_bundle.fallback_full_prompt));
            if is_sequential && binding.transport == AgentTransport::AntigravityConversation {
                obj.insert(lokiro_core::METADATA_CAPTURE_WAITING_FOR_USER.into(), json!(true));
            }
            if let Some(ref prev_dir) = previous_working_dir {
                obj.insert(lokiro_core::METADATA_PREVIOUS_WORKING_DIR.into(), json!(prev_dir));
            }
            if let Some(ref sess) = compatible_session {
                obj.insert("single_window_conversation_id".into(), json!(sess.conversation_id));
            }
        }
        let approval_callback = (binding.transport == AgentTransport::CodexAppServer).then(|| {
            spawn_approval_bridge_relay(state.clone(), workspace_id.to_string(), Some(run_id.to_string()), Some(task_id.to_string()), Some(agent_id.clone())).into_callback()
        });

        let (events_tx, events_rx) = mpsc::channel(64);
        let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(binding.telemetry.clone())));
        let events_handle = spawn_adapter_event_relay_with_state(
            Some(state.clone()), state.store.clone(), workspace_id.to_string(), Some(run_id.to_string()), task_id.to_string(), agent_id.clone(), step_phase,
            TelemetryRelayContext { transport: binding.transport, shared: runtime_telemetry.clone(), sync_agent_metadata: true, job_ids: vec![step_job.id.clone()] }, inherited_from_parent, events_rx,
        );

        let same_task_owns_session = || {
            !is_sequential
                || session_strategy == "task_resume"
                || compatible_session
                    .as_ref()
                    .is_some_and(|s| s.window_task_sequence.last().map(String::as_str) == Some(task_id))
        };
        let reattach_ag_conv = if is_first_turn
            && binding.transport == AgentTransport::AntigravityConversation
            && let Some(SessionContinuation::Resume { ref session_id }) = session_continuation
            && same_task_owns_session()
            && let Some(ag) = resolve_antigravity_adapter_for_recovery(state).await
            && let Ok(conv) = ag.get_conversation(session_id).await
            && extract_conversation_state_and_summary(&conv).0 == "RUN_STATE_RUNNING"
        { Some((ag, session_id.clone())) } else { None };
        is_first_turn = false;

        let turn_step_id = if pending_clarification_reply.is_some() { format!("{step_id}-clarify-{clarification_round}") } else { step_id.to_string() };
        let ctx = ExecutionContext {
            workspace_id: workspace_id.to_string(), run_id: Some(run_id.to_string()), step_id: turn_step_id.clone(), agent_id: agent_id.clone(), task: task.clone(),
            workspace_root: resolved_ws_root, working_dir: working_dir.clone(), mcp_server_url: Some(step_mcp_server_url.clone()),
            prompt: effective_prompt.clone(), system_prompt: effective_sys_prompt, session_continuation: session_continuation.clone(),
            cache_key: cache_key.clone(), conversation_history,
            model: binding.telemetry.adapter_model.clone(), effort: binding.effort, approval_handler: approval_callback, metadata: exec_metadata,
        };

        let exec_result = if let Some((ag, prior_cid)) = reattach_ag_conv {
            let _ = state.store.report_task_progress(workspace_id, Some(run_id), task_id, &agent_id, Some(20), &format!("Re-attaching to running Antigravity conversation {prior_cid}")).await;
            ag.attach_and_wait_with_options(turn_step_id.clone(), task_id.to_string(), prior_cid, binding.telemetry.effective_model.clone(), is_sequential, events_tx).await
        } else { adapter.execute(ctx, events_tx).await };

        let outcome = match exec_result {
            Ok(o) => { let _ = events_handle.await; o }
            Err(err) => {
                let _ = events_handle.await;
                let _ = state.store.finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                if let Some((wt, tb)) = worktree_pair {
                    let _ = checkpoint_or_cleanup_worktree(state, &PendingWorktreeMerge { worktree: wt, target_branch: tb, run_id: run_id.to_string(), task_id: task_id.to_string() }, &task.title, "step_failed").await;
                }
                return Err(err);
            }
        };

        let (final_telemetry, conv_id) = finalize_live_execution_telemetry(
            state, workspace_id, run_id, task_id, &turn_step_id, &[&agent_id], &agent_id, binding.provider, binding.transport, step_phase, &effective_prompt, &runtime_telemetry, &outcome,
        ).await;

        if let Some(ref cid) = conv_id {
            let mut next_turns = compatible_session.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
            append_session_turn_bounded(&mut next_turns, effective_prompt, outcome.summary.clone());

            let mut seen_task_ids = compatible_session.as_ref().map(|s| s.seen_task_ids.clone()).unwrap_or_default();
            if !seen_task_ids.iter().any(|id| id == &task.id) { seen_task_ids.push(task.id.clone()); }

            let mut window_task_sequence = compatible_session.as_ref().map(|s| s.window_task_sequence.clone()).unwrap_or_default();
            if !window_task_sequence.iter().any(|id| id == &task.id) { window_task_sequence.push(task.id.clone()); }

            let mut delivered_note_ids = compatible_session.as_ref().map(|s| s.delivered_incremental_note_ids.clone()).unwrap_or_default();
            for nid in &prompt_bundle.delivered_incremental_note_ids {
                if !delivered_note_ids.iter().any(|existing| existing == nid) { delivered_note_ids.push(nid.clone()); }
            }
            if delivered_note_ids.len() > 64 {
                let drain = delivered_note_ids.len() - 64;
                delivered_note_ids.drain(0..drain);
            }
            let delivered_set: HashSet<&str> = delivered_note_ids.iter().map(String::as_str).collect();
            let remaining_pending_notes: Vec<IncrementalDialogueNote> = compatible_session.as_ref()
                .map(|s| s.pending_incremental_notes.iter().filter(|n| !delivered_set.contains(n.id.as_str())).cloned().collect())
                .unwrap_or_default();
            let mut clarification_rounds_by_task = compatible_session.as_ref().map(|s| s.clarification_rounds_by_task.clone()).unwrap_or_default();
            if clarification_round > 0 { clarification_rounds_by_task.insert(task.id.clone(), clarification_round as u32); }

            let session = SharedConversationSession {
                conversation_id: cid.clone(), provider: binding.provider, transport: binding.transport, model: final_telemetry.effective_model.clone(), turns: next_turns,
                frozen_system_prompt: Some(prompt_bundle.effective_system_prefix.clone()), prefix_sha256: Some(prompt_bundle.prefix_sha256.clone()),
                seen_doc_versions: prompt_bundle.delivered_doc_versions.clone(), seen_message_ids: prompt_bundle.delivered_message_ids.clone(),
                seen_handoff_fingerprints: prompt_bundle.delivered_handoff_fingerprints.clone(), seen_supplement_count: prompt_bundle.total_supplement_count, seen_task_ids,
                pending_incremental_notes: remaining_pending_notes, delivered_incremental_note_ids: delivered_note_ids, window_task_sequence, clarification_rounds_by_task,
            };
            save_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task_session_key, &session).await;
            if is_sequential {
                save_single_window_session(&state.store, workspace_id, run_id, &session).await;
                sync_shared_conv_meta(state, task_id, cid, binding.provider, binding.transport, Some(workspace_id), true).await;
            } else {
                if matches!(session_strategy, "serial_sibling_resume" | "parent_rollup_resume") && let Some(ref sk) = session_key {
                    save_workspace_shared_session(&state.store, workspace_id, Some(run_id), sk, &session).await;
                }
                sync_shared_conv_meta(state, task_id, cid, binding.provider, binding.transport, Some(workspace_id), false).await;
            }
            compatible_session = Some(session);
        }

        if let Some(candidate) = extract_generated_title_from_outcome(&outcome) {
            maybe_sync_generated_task_title(&state.store, task_id, &candidate, "execution_outcome").await;
        }

        // Post-turn dialogue triage (before `reconcile_task_outcome`): detect model questions & supplemental findings.
        let current_status = state.store.get_task(task_id).await.map(|t| t.status).unwrap_or(task.status);
        let outcome_diff = outcome.raw_output.as_ref().and_then(|v| read_nonempty_json_str(v, "diff_summary"));
        let (decision, next_task) = evaluate_step_dialogue_triage(
            state, workspace_id, workspace_root, run_id, compiled_plan, &task, &outcome, outcome_diff.as_deref(), &binding, clarification_round,
        ).await;

        match decision.action {
            DialogueTriageAction::ProceedAsIs => { final_outcome = outcome; break; }
            DialogueTriageAction::AnswerInSameWindow => {
                let can_continue = clarification_round < MAX_CLARIFICATION_ROUNDS
                    && matches!(current_status, TaskStatus::Claimed | TaskStatus::Running)
                    && decision.clarification_reply.as_deref().is_some_and(|r| !r.trim().is_empty());
                if can_continue {
                    let reply_text = decision.clarification_reply.clone().unwrap_or_default();
                    clarification_round += 1;
                    record_clarification_reply(state, workspace_id, run_id, task_id, &agent_id, clarification_round, conv_id.as_deref(), &decision, &reply_text, &mut compatible_session, exec_mode).await;
                    if let Some(ref cid) = conv_id { session_continuation = Some(SessionContinuation::Resume { session_id: cid.clone() }); }
                    pending_clarification_reply = Some(reply_text);
                    continue;
                }
                if matches!(current_status, TaskStatus::Claimed | TaskStatus::Running) {
                    let _ = escalate_step_dialogue_to_human(state, workspace_id, run_id, &task, &agent_id, conv_id.as_deref(), clarification_round, &outcome.summary, &decision, worktree_pair).await?;
                    let _ = state.store.finish_runtime_job(&step_job.id, RuntimeJobStatus::Completed, None).await;
                    return Ok(());
                }
                final_outcome = outcome;
                break;
            }
            DialogueTriageAction::AppendIncrementalContext => {
                apply_incremental_context_notes(state, workspace_id, run_id, &task, next_task.as_ref(), &agent_id, conv_id.as_deref(), &decision, &mut compatible_session, exec_mode).await;
                final_outcome = outcome;
                break;
            }
            DialogueTriageAction::AdjustNextTaskContent => {
                apply_next_task_content_adjustment(state, workspace_id, run_id, &task, next_task.as_ref(), &agent_id, conv_id.as_deref(), &decision, &mut compatible_session, exec_mode).await;
                final_outcome = outcome;
                break;
            }
            DialogueTriageAction::EscalateToHuman => {
                if matches!(current_status, TaskStatus::Claimed | TaskStatus::Running) {
                    let _ = escalate_step_dialogue_to_human(state, workspace_id, run_id, &task, &agent_id, conv_id.as_deref(), clarification_round, &outcome.summary, &decision, worktree_pair).await?;
                    let _ = state.store.finish_runtime_job(&step_job.id, RuntimeJobStatus::Completed, None).await;
                    return Ok(());
                }
                final_outcome = outcome;
                break;
            }
        }
    }

    if let Err(err) = reconcile_task_outcome(state, workspace_id, run_id, compiled_plan, &task, &agent_id, &final_outcome.summary, worktree_pair).await {
        let _ = state.store.finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
        return Err(err);
    }
    let _ = state.store.finish_runtime_job(&step_job.id, RuntimeJobStatus::Completed, None).await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn finalize_live_execution_telemetry(
    state: &AppState, workspace_id: &str, run_id: &str, task_id: &str, step_id: &str, agent_ids: &[&str], primary_agent_id: &str, provider: AgentProvider,
    transport: AgentTransport, step_phase: &str, prompt_for_usage: &str, runtime_telemetry: &Arc<tokio::sync::Mutex<RuntimeTelemetryState>>, outcome: &lokiro_runtime::ExecutionOutcome,
) -> (ModelTelemetrySpec, Option<String>) {
    let (final_telemetry, conv_id, needs_sync) = {
        let mut g = runtime_telemetry.lock().await;
        g.merge_outcome(outcome);
        let needs_sync = g.mark_sync_needed();
        (g.telemetry.clone(), g.conversation_id.clone(), needs_sync)
    };
    if let Some((sync_tel, sync_cid)) = needs_sync { for aid in agent_ids { sync_agent_model_telemetry(&state.store, aid, &sync_tel, sync_cid.as_deref()).await; } }
    record_antigravity_project_outcome(state, workspace_id, Some(run_id), Some(task_id), Some(primary_agent_id), step_phase, outcome).await;
    record_step_usage(state, workspace_id, Some(run_id), Some(task_id), Some(step_id), Some(primary_agent_id), provider, transport, final_telemetry.effective_model.as_deref(), step_phase, prompt_for_usage, outcome).await;
    (final_telemetry, conv_id)
}

async fn sync_shared_conv_meta(
    state: &AppState,
    task_id: &str,
    cid: &str,
    provider: AgentProvider,
    transport: AgentTransport,
    workspace_id: Option<&str>,
    is_single_window: bool,
) {
    let mut kvs = vec![
        ("shared_conversation_id", json!(cid)),
        ("shared_conversation_provider", json!(provider.as_str())),
        ("shared_conversation_transport", json!(transport.as_str())),
    ];
    if is_single_window {
        kvs.push(("single_window_conversation_id", json!(cid)));
    }
    if let Some(ws_id) = workspace_id { kvs.push(("workspace_id", json!(ws_id))); }
    merge_task_metadata(state, task_id, &kvs).await;
}

#[allow(clippy::too_many_arguments)]
async fn execute_live_shared_group(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, compiled_plan: &CompiledPlan, parent_task_id: &str, steps_and_tasks: &[(lokiro_core::RunStep, TaskNode)], mut binding: ResolvedLiveBinding,
) -> LokiroResult<()> {
    let Some(adapter) = binding.adapter.take() else { return Ok(()); };
    let parent_task = state.store.get_task(parent_task_id).await.ok();
    let parent_title = parent_task.as_ref().map(|t| t.title.clone()).unwrap_or_else(|| parent_task_id.to_string());

    struct PreparedSibling { task: TaskNode, agent_id: String, job_id: String, working_dir: PathBuf, worktree_pair: Option<(WorktreeInfo, String)> }
    let (mut prepared, sibling_count) = (Vec::with_capacity(steps_and_tasks.len()), steps_and_tasks.len());
    let cleanup_prepared = |items: Vec<PreparedSibling>, fail_err: LokiroError| {
        let (state, workspace_id, run_id) = (state.clone(), workspace_id.to_string(), run_id.to_string());
        async move {
            let err_msg = fail_err.to_string();
            for p in items {
                let _ = state.store.finish_runtime_job(&p.job_id, RuntimeJobStatus::Failed, Some(&err_msg)).await;
                if let Some((wt, tb)) = p.worktree_pair { let _ = checkpoint_or_cleanup_worktree(&state, &PendingWorktreeMerge { worktree: wt, target_branch: tb, run_id: run_id.clone(), task_id: p.task.id.clone() }, &p.task.title, "shared_group_failed").await; }
                handle_worker_step_error(&state, &workspace_id, &run_id, &p.task.id, &p.agent_id, &fail_err).await;
            }
        }
    };

    for (step, task) in steps_and_tasks {
        let agent_id = match register_and_claim_live_worker(state, workspace_id, run_id, task, &binding, Some(parent_task_id)).await {
            Ok(id) => id,
            Err(err) => {
                let err_copy = match &err { LokiroError::Conflict(m) => LokiroError::Conflict(m.clone()), LokiroError::LeaseDenied(m) => LokiroError::LeaseDenied(m.clone()), o => LokiroError::Runtime(o.to_string()) };
                cleanup_prepared(prepared, err_copy).await;
                return Err(err);
            }
        };
        let job = match state.store.create_runtime_job(make_bound_runtime_job(workspace_id, run_id, &task.id, RuntimeJobKind::SharedGroup, &binding, &agent_id, json!({ "parent_task_id": parent_task_id, "step_id": step.id }))).await {
            Ok(j) => j,
            Err(err) => { cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await; return Err(err); }
        };
        emit_step_dispatched(state, workspace_id, workspace_root, run_id, &task.id, &agent_id, &binding.telemetry, json!({
            "provider": binding.provider, "transport": binding.transport, "agent_id": agent_id, "phase": "executing", "step_role": "leaf", "shared_conversation": true, "shared_parent_task_id": parent_task_id, "shared_sibling_count": sibling_count,
        })).await;
        let _ = state.store.report_task_progress(workspace_id, Some(run_id), &task.id, &agent_id, Some(5), "Shared worker started execution").await;
        match provision_step_worktree(state, workspace_id, workspace_root, run_id, task, &agent_id).await {
            Ok((working_dir, worktree_pair)) => prepared.push(PreparedSibling { task: task.clone(), agent_id, job_id: job.id, working_dir, worktree_pair }),
            Err(err) => {
                let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                handle_worker_step_error(state, workspace_id, run_id, &task.id, &agent_id, &err).await;
                cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await;
                return Err(err);
            }
        }
    }

    let prompt_entries: Vec<(&TaskNode, &str, &Path)> = prepared.iter().map(|p| (&p.task, p.agent_id.as_str(), p.working_dir.as_path())).collect();
    let group_prompt = build_shared_group_prompt(state, workspace_id, workspace_root, run_id, parent_task_id, &parent_title, compiled_plan, &prompt_entries).await;
    let lead = &prepared[0];
    let targets: Vec<(String, String)> = prepared.iter().map(|p| (p.task.id.clone(), p.agent_id.clone())).collect();
    let job_ids: Vec<String> = prepared.iter().map(|p| p.job_id.clone()).collect();

    let (events_tx, events_rx) = mpsc::channel(64);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(binding.telemetry.clone())));
    let events_handle = spawn_shared_group_event_relay_with_state(
        Some(state.clone()), state.store.clone(), workspace_id.to_string(), run_id.to_string(), parent_task_id.to_string(), targets,
        TelemetryRelayContext { transport: binding.transport, shared: runtime_telemetry.clone(), sync_agent_metadata: true, job_ids }, events_rx,
    );

    let full_group_prompt = format!("{}\n\n{}", group_prompt.system_prefix, group_prompt.dynamic_body);
    let mut group_meta = lead.task.metadata.clone();
    clear_exec_conversation_title_override(&mut group_meta);
    if let Some(obj) = group_meta.as_object_mut() {
        obj.insert("conversation_tags".into(), json!(["shared-context", format!("parent:{parent_task_id}")]));
        obj.insert("fallback_full_prompt".into(), json!(full_group_prompt));
    }
    let resolved_ws_root = enrich_workspace_exec_metadata(state, &mut group_meta, workspace_id, workspace_root).await;
    let mut group_anchor_task = parent_task.unwrap_or_else(|| lead.task.clone());
    if group_anchor_task.isolation_mode == IsolationMode::ReadOnly { group_anchor_task.isolation_mode = lead.task.isolation_mode; }
    let (eff_prompt, eff_sys) = if matches!(binding.transport, AgentTransport::CodexApi | AgentTransport::GeminiApi | AgentTransport::AntigravityConversation) {
        (group_prompt.dynamic_body, Some(group_prompt.system_prefix.clone()))
    } else { (full_group_prompt.clone(), None) };

    let step_id = format!("shared-{}", short_id(parent_task_id));
    let group_mcp_server_url = resolve_step_mcp_server_url(state, workspace_id, &lead.task, binding.provider).await;
    let group_approval_callback = (binding.transport == AgentTransport::CodexAppServer).then(|| {
        spawn_approval_bridge_relay(
            state.clone(),
            workspace_id.to_string(),
            Some(run_id.to_string()),
            Some(parent_task_id.to_string()),
            Some(lead.agent_id.clone()),
        ).into_callback()
    });
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(), run_id: Some(run_id.to_string()), step_id: step_id.clone(), agent_id: lead.agent_id.clone(), task: group_anchor_task,
        workspace_root: resolved_ws_root.clone(), working_dir: resolved_ws_root, mcp_server_url: Some(group_mcp_server_url),
        prompt: eff_prompt, system_prompt: eff_sys, session_continuation: None, cache_key: Some(lokiro_core::derive_prompt_cache_key(workspace_id, &group_prompt.prefix_sha256)),
        conversation_history: Vec::new(), model: binding.telemetry.adapter_model.clone(), effort: binding.effort, approval_handler: group_approval_callback, metadata: group_meta,
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(o) => { let _ = events_handle.await; o }
        Err(err) => { let _ = events_handle.await; cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await; return Err(err); }
    };

    let agent_refs: Vec<&str> = prepared.iter().map(|p| p.agent_id.as_str()).collect();
    let (final_telemetry, conv_id) = finalize_live_execution_telemetry(state, workspace_id, run_id, parent_task_id, &step_id, &agent_refs, &lead.agent_id, binding.provider, binding.transport, "executing", &full_group_prompt, &runtime_telemetry, &outcome).await;
    if let Some(ref cid) = conv_id {
        let session = SharedConversationSession {
            conversation_id: cid.clone(), provider: binding.provider, transport: binding.transport, model: final_telemetry.effective_model.clone(), turns: Vec::new(),
            frozen_system_prompt: Some(group_prompt.system_prefix), prefix_sha256: Some(group_prompt.prefix_sha256), seen_doc_versions: group_prompt.delivered_doc_versions,
            seen_message_ids: group_prompt.delivered_message_ids, seen_handoff_fingerprints: group_prompt.delivered_handoff_fingerprints, seen_supplement_count: 0,
            seen_task_ids: prepared.iter().map(|p| p.task.id.clone()).collect(),
            pending_incremental_notes: Vec::new(), delivered_incremental_note_ids: Vec::new(), window_task_sequence: Vec::new(), clarification_rounds_by_task: BTreeMap::new(),
        };
        save_workspace_shared_session(&state.store, workspace_id, Some(run_id), parent_task_id, &session).await;
        merge_task_metadata(state, parent_task_id, &[("shared_conversation_id", json!(cid)), ("workspace_id", json!(workspace_id))]).await;
    }
    if let Some(candidate) = extract_generated_title_from_outcome(&outcome) { maybe_sync_generated_task_title(&state.store, parent_task_id, &candidate, "shared_execution_outcome").await; }

    // Parallelize independent worktree diff/commit across all siblings before serializing merges.
    type WorktreeCommitResult = (Option<String>, bool);
    let mut precomputed_commits: Vec<Option<WorktreeCommitResult>> = vec![None; prepared.len()];
    let mut commit_set: JoinSet<(usize, Option<WorktreeCommitResult>)> = JoinSet::new();
    for (idx, p) in prepared.iter().enumerate() {
        let (st, tid, title, wt_opt, cid_opt, prov, trans) = (state.clone(), p.task.id.clone(), p.task.title.clone(), p.worktree_pair.clone(), conv_id.clone(), binding.provider, binding.transport);
        commit_set.spawn(async move {
            if let Some(ref cid) = cid_opt { sync_shared_conv_meta(&st, &tid, cid, prov, trans, None, false).await; }
            let res = match wt_opt { Some((ref wt, ref tb)) => Some(commit_worktree_and_check_ahead(&st, wt, tb, &tid, &title).await), None => None };
            (idx, res)
        });
    }
    while let Some(Ok((idx, commit_res))) = commit_set.join_next().await { precomputed_commits[idx] = commit_res; }

    for (p, precomputed) in prepared.into_iter().zip(precomputed_commits) {
        if let Err(err) = reconcile_task_outcome_with_precomputed_commit(state, workspace_id, run_id, compiled_plan, &p.task, &p.agent_id, &outcome.summary, p.worktree_pair, precomputed).await {
            let _ = state.store.finish_runtime_job(&p.job_id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
            return Err(err);
        }
        let _ = state.store.finish_runtime_job(&p.job_id, RuntimeJobStatus::Completed, None).await;
    }
    Ok(())
}

pub(super) async fn commit_worktree_and_check_ahead(state: &AppState, wt_info: &WorktreeInfo, target_branch: &str, task_id: &str, task_title: &str) -> (Option<String>, bool) {
    let wt_lock = state.repo_lock(wt_info.worktree_path.clone()).await;
    let _wt_guard = wt_lock.lock().await;
    let diff_summary = match state.worktree_mgr.capture_diff_summary(&wt_info.worktree_path).await {
        Ok(diff) if !diff.changed_files.is_empty() => Some(format!("{} files: {}", diff.changed_files.len(), diff.stat)),
        _ => None,
    };
    let committed = match state.worktree_mgr.commit_worktree_changes(&wt_info.worktree_path, &format!("lokiro({}): {}", short_id(task_id), task_title)).await {
        Ok(sha_opt) => sha_opt,
        Err(err) => { tracing::warn!(worktree = %wt_info.worktree_path.display(), %task_id, error = %err, "commit_worktree_changes failed"); None }
    };
    drop(_wt_guard);
    let has_commits = committed.is_some() || state.worktree_mgr.has_commits_ahead(&wt_info.repo_root, &wt_info.branch, target_branch).await;
    (diff_summary, has_commits)
}
