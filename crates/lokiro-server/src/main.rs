//! Lokiro HTTP/WebSocket control plane and CLI entrypoint (`lokiro`).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use lokiro_mcp::{
    build_streamable_http_service_with_managers, run_stdio_proxy, run_stdio_server,
};
use lokiro_runtime::AntigravityConnector;
use lokiro_store::Store;

use lokiro_server::app::build_app;
use lokiro_server::cli::{Cli, Commands};
use lokiro_server::orchestrator::spawn_orchestrator;
use lokiro_server::state::AppState;

fn configured_serve_worker_threads() -> usize {
    std::env::var("LOKIRO_WORKER_THREADS")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 16))
        .unwrap_or(2)
}

fn main() -> anyhow::Result<()> {
    // Write logs to stderr so `lokiro mcp-stdio` never pollutes JSON-RPC on stdout.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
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
        } => {
            let workers = configured_serve_worker_threads();
            let rt = if workers <= 1 {
                tokio::runtime::Builder::new_current_thread()
                    .max_blocking_threads(6)
                    .thread_keep_alive(Duration::from_secs(15))
                    .thread_stack_size(512 * 1024)
                    .enable_all()
                    .build()?
            } else {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(workers)
                    .max_blocking_threads(6)
                    .thread_keep_alive(Duration::from_secs(15))
                    .thread_stack_size(512 * 1024)
                    .enable_all()
                    .build()?
            };
            rt.block_on(run_serve(host, port, db, web_dir))
        }
        Commands::McpStdio { hub, db } => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(run_mcp_stdio(hub, db))
        }
        Commands::InitConnectors { workspace, port } => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(run_init_connectors(workspace, port))
        }
    }
}

async fn run_serve(host: String, port: u16, db: PathBuf, web_dir: PathBuf) -> anyhow::Result<()> {
    let store = Store::connect_path(&db).await?;
    let (state, cmd_rx) = AppState::with_port(store, port);
    let _orchestrator = spawn_orchestrator(state.clone(), cmd_rx);

    let mcp_service = build_streamable_http_service_with_managers(
        state.store.clone(),
        state.worktree_mgr.clone(),
        state.lease_mgr.clone(),
    );
    let mcp_router = Some(Router::new().nest_service("/mcp", mcp_service));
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

async fn run_mcp_stdio(hub: Option<String>, db: PathBuf) -> anyhow::Result<()> {
    if let Some(hub_url) = hub {
        tracing::info!(%hub_url, "Starting Lokiro MCP stdio proxy");
        run_stdio_proxy(&hub_url).await
    } else {
        tracing::info!(db = %db.display(), "Starting direct Lokiro MCP stdio server");
        let store = Store::connect_path(&db).await?;
        run_stdio_server(store).await
    }
}

async fn run_init_connectors(workspace: PathBuf, port: u16) -> anyhow::Result<()> {
    let config_path = AntigravityConnector::write_mcp_config(&workspace, port).await?;
    let codex_cmd = AntigravityConnector::codex_mcp_add_command(port);
    println!("Wrote Antigravity MCP config: {}", config_path.display());
    println!("To register Lokiro with Codex CLI, run:");
    println!("  {codex_cmd}");
    Ok(())
}
