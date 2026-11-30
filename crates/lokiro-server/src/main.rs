//! Lokiro HTTP/WebSocket control plane and CLI entrypoint (`lokiro`).

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use lokiro_runtime::AntigravityConnector;
use lokiro_store::Store;

use lokiro_server::app::build_app;
use lokiro_server::cli::{Cli, Commands};
use lokiro_server::orchestrator::spawn_orchestrator;
use lokiro_server::state::AppState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Serve {
            port,
            host,
            db,
            web_dir,
        } => run_serve(host, port, db, web_dir).await,
        Commands::McpStdio { hub, db } => run_mcp_stdio(hub, db).await,
        Commands::InitConnectors { workspace, port } => run_init_connectors(workspace, port).await,
    }
}

async fn run_serve(host: String, port: u16, db: PathBuf, web_dir: PathBuf) -> anyhow::Result<()> {
    let store = Store::connect_path(&db).await?;
    let (state, cmd_rx) = AppState::with_port(store, port);
    let _orchestrator = spawn_orchestrator(state.clone(), cmd_rx);

    // TODO(checkpoint-2): wire lokiro_mcp::build_streamable_http_service
    let mcp_router: Option<axum::Router> = None;
    let web_dist = if web_dir.is_dir() {
        Some(web_dir)
    } else {
        None
    };

    let app = build_app(state, mcp_router, web_dist);
    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    let listener = TcpListener::bind(addr).await?;
    tracing::info!("Lokiro control plane listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn run_mcp_stdio(hub: String, db: PathBuf) -> anyhow::Result<()> {
    let _store = Store::connect_path(&db).await?;
    // TODO(checkpoint-2): wire lokiro_mcp::run_stdio_server(store, &hub)
    tracing::info!(
        %hub,
        db = %db.display(),
        "MCP stdio transport awaiting checkpoint-2 lokiro-mcp wiring"
    );
    Ok(())
}

async fn run_init_connectors(workspace: PathBuf, port: u16) -> anyhow::Result<()> {
    let config_path = AntigravityConnector::write_mcp_config(&workspace, port).await?;
    let codex_cmd = AntigravityConnector::codex_mcp_add_command(port);
    println!("Wrote Antigravity MCP config: {}", config_path.display());
    println!("To register Lokiro with Codex CLI, run:");
    println!("  {codex_cmd}");
    Ok(())
}
