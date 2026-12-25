use super::*;

use lokiro_runtime::PruneWorktreesReport;

#[derive(Debug, Default, Deserialize)]
struct PruneWorktreesRequest { #[serde(default)] dry_run: bool, #[serde(default)] include_checkpoints: bool }

pub(super) async fn list_workspace_worktrees(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<orchestrator::WorkspaceWorktreesInventory>> {
    Ok(Json(orchestrator::inspect_workspace_worktrees(&state, &id).await?))
}

pub(super) async fn prune_workspace_worktrees(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, body: axum::body::Bytes,
) -> ApiResult<Json<PruneWorktreesReport>> {
    let req: PruneWorktreesRequest = parse_optional_json_body(&body, "prune worktrees")?;
    Ok(Json(orchestrator::prune_workspace_stale_worktrees(&state, &id, req.dry_run, req.include_checkpoints).await?))
}
