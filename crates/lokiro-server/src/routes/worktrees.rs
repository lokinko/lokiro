use super::*;

use lokiro_runtime::PruneWorktreesReport;

#[derive(Debug, Default, Deserialize)]
pub(super) struct PruneWorktreesRequest {
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    include_checkpoints: bool,
}

pub(super) async fn list_workspace_worktrees(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<orchestrator::WorkspaceWorktreesInventory>> {
    let inventory = orchestrator::inspect_workspace_worktrees(&state, &id).await?;
    Ok(Json(inventory))
}

pub(super) async fn prune_workspace_worktrees(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: axum::body::Bytes,
) -> ApiResult<Json<PruneWorktreesReport>> {
    let req = if body.iter().all(|b| b.is_ascii_whitespace()) {
        PruneWorktreesRequest::default()
    } else {
        serde_json::from_slice::<PruneWorktreesRequest>(&body)
            .map_err(|err| LokiroError::Validation(format!("invalid prune worktrees payload: {err}")))?
    };

    let report = orchestrator::prune_workspace_stale_worktrees(
        &state,
        &id,
        req.dry_run,
        req.include_checkpoints,
    )
    .await?;
    Ok(Json(report))
}
