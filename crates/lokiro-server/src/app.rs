//! Decoupled Axum router builder combining REST API, WebSocket stream, optional MCP router,
//! and static SPA fallback serving (`web/dist`).

use std::path::PathBuf;

use axum::Router;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

use crate::routes;
use crate::state::AppState;
use crate::ws;

/// Builds the complete Axum [`Router`] for the Lokiro control plane.
///
/// `mcp_router` is accepted as an optional decoupled router so `lokiro-server` compiles and
/// tests cleanly independently of `lokiro-mcp` (and mounts seamlessly when `Some(r)` is passed).
pub fn build_app(
    state: AppState,
    mcp_router: Option<Router>,
    web_dist: Option<PathBuf>,
) -> Router {
    let mut app = Router::new()
        .merge(routes::router())
        .merge(ws::router())
        .with_state(state);

    if let Some(mcp) = mcp_router {
        app = app.merge(mcp);
    }

    if let Some(dist_dir) = web_dist
        && dist_dir.is_dir()
    {
        let index_html = dist_dir.join("index.html");
        let serve_dir = ServeDir::new(&dist_dir).fallback(ServeFile::new(index_html));
        app = app.fallback_service(serve_dir);
    }

    app.layer(CorsLayer::permissive())
}
