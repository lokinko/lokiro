//! Lokiro HTTP/WebSocket control plane and CLI entrypoint (`lokiro`).

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use lokiro_mcp::{ build_streamable_http_service_with_managers, run_stdio_proxy, run_stdio_server };
use lokiro_runtime::{ AntigravityConnector, PruneWorktreesReport, WorktreeManager };
use lokiro_store::Store;

use lokiro_server::app::build_app;
use lokiro_server::cli::{Cli, Commands};
use lokiro_server::orchestrator::{ prune_workspace_stale_worktrees, shutdown_orchestrator_and_store, spawn_orchestrator };
use lokiro_server::state::AppState;
use lokiro_server::workspace_path::{ find_workspace_by_path_key, resolve_local_workspace_root_path, workspace_path_key };

fn configured_serve_worker_threads() -> usize {
    std::env::var("LOKIRO_WORKER_THREADS").ok().and_then(|s| s.trim().parse::<usize>().ok()).map(|n| n.clamp(1, 16)).unwrap_or(2)
}

fn main() -> anyhow::Result<()> {
    // Write logs to stderr so `lokiro mcp-stdio` never pollutes JSON-RPC on stdout.
    tracing_subscriber::fmt().with_writer(std::io::stderr).with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))).init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Serve { port, host, db, web_dir } => {
            let workers = configured_serve_worker_threads();
            let rt = if workers <= 1 {
                tokio::runtime::Builder::new_current_thread().max_blocking_threads(6).thread_keep_alive(Duration::from_secs(15)).thread_stack_size(512 * 1024).enable_all().build()?
            } else { tokio::runtime::Builder::new_multi_thread().worker_threads(workers).max_blocking_threads(6).thread_keep_alive(Duration::from_secs(15)).thread_stack_size(512 * 1024).enable_all().build()? };
            rt.block_on(run_serve(host, port, db, web_dir))
        }
        Commands::McpStdio { hub, db } => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            rt.block_on(run_mcp_stdio(hub, db))
        }
        Commands::InitConnectors { workspace, port } => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            rt.block_on(run_init_connectors(workspace, port))
        }
        Commands::PruneWorktrees { workspace, db, dry_run, include_checkpoints } => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            rt.block_on(run_prune_worktrees(workspace, db, dry_run, include_checkpoints))
        }
    }
}

#[cfg(windows)]
async fn shutdown_signal() {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    static SHUTDOWN_FLAG: AtomicBool = AtomicBool::new(false);
    static SHUTDOWN_NOTIFY: OnceLock<Notify> = OnceLock::new();

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }

    unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> i32 {
        // CTRL_C_EVENT (0), CTRL_BREAK_EVENT (1), CTRL_CLOSE_EVENT (2),
        // CTRL_LOGOFF_EVENT (5), CTRL_SHUTDOWN_EVENT (6).
        if matches!(ctrl_type, 0 | 1 | 2 | 5 | 6) {
            let already_triggered = SHUTDOWN_FLAG.swap(true, Ordering::SeqCst);
            if let Some(notify) = SHUTDOWN_NOTIFY.get() {
                notify.notify_waiters();
            }
            // Handle first Ctrl+C/Break gracefully; allow a second interrupt to fall through if stuck.
            if matches!(ctrl_type, 0 | 1) && already_triggered {
                return 0;
            }
            return 1;
        }
        0
    }

    struct CtrlHandlerGuard;
    impl Drop for CtrlHandlerGuard {
        fn drop(&mut self) {
            // SAFETY: Unregisters the exact static handler registered below.
            unsafe {
                let _ = SetConsoleCtrlHandler(Some(ctrl_handler), 0);
            }
        }
    }

    SHUTDOWN_FLAG.store(false, Ordering::SeqCst);
    let notify = SHUTDOWN_NOTIFY.get_or_init(Notify::new);

    // SAFETY: `ctrl_handler` has the Win32 PHANDLER_ROUTINE ABI and touches only static atomics/Notify.
    let registered = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), 1) } != 0;
    if !registered {
        tracing::warn!("failed to register Windows console Ctrl handler for graceful shutdown");
        std::future::pending::<()>().await;
        return;
    }
    let _guard = CtrlHandlerGuard;

    loop {
        let notified = notify.notified();
        if SHUTDOWN_FLAG.load(Ordering::SeqCst) {
            break;
        }
        notified.await;
    }
}

#[cfg(unix)]
async fn shutdown_signal() {
    use std::ffi::c_int;
    use std::sync::atomic::{AtomicBool, Ordering};

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;

    static SHUTDOWN_FLAG: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" {
        fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
    }

    extern "C" fn handle_signal(_sig: c_int) {
        SHUTDOWN_FLAG.store(true, Ordering::SeqCst);
    }

    SHUTDOWN_FLAG.store(false, Ordering::SeqCst);
    // SAFETY: `handle_signal` only performs an async-signal-safe atomic store.
    unsafe {
        let _ = signal(SIGINT, handle_signal);
        let _ = signal(SIGTERM, handle_signal);
    }

    while !SHUTDOWN_FLAG.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(not(any(windows, unix)))]
async fn shutdown_signal() {
    std::future::pending::<()>().await;
}

async fn run_serve(host: String, port: u16, db: PathBuf, web_dir: PathBuf) -> anyhow::Result<()> {
    let store = Store::connect_path(&db).await?;
    let (state, cmd_rx) = AppState::with_port(store, port);
    let orchestrator = spawn_orchestrator(state.clone(), cmd_rx);

    let mcp_service = build_streamable_http_service_with_managers(state.store.clone(), state.worktree_mgr.clone(), state.lease_mgr.clone());
    let mcp_router = Some(Router::new().nest_service("/mcp", mcp_service));
    let web_dist = if web_dir.is_dir() { Some(web_dir) } else { None };

    let app = build_app(state.clone(), mcp_router, web_dist);
    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    let listener = TcpListener::bind(addr).await?;
    tracing::info!("Lokiro control plane listening on http://{addr}");

    let serve_result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;

    tracing::info!("Shutdown signal received; stopping orchestrator and flushing SQLite WAL...");
    shutdown_orchestrator_and_store(&state, orchestrator).await;
    state.store.pool().close().await;
    tracing::info!("Lokiro control plane shut down cleanly");

    serve_result?;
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

async fn run_prune_worktrees(workspace: PathBuf, db: PathBuf, dry_run: bool, include_checkpoints: bool) -> anyhow::Result<()> {
    let raw_ws = workspace.to_string_lossy().trim().to_string();
    let normalized_root = resolve_local_workspace_root_path(&raw_ws);
    let repo_root = if normalized_root.is_empty() { workspace.clone() } else { PathBuf::from(&normalized_root) };

    let report: PruneWorktreesReport = if db.is_file() {
        let store = Store::connect_path(&db).await?;
        let matched_ws = match store.get_workspace(&raw_ws).await {
            Ok(ws) => Some(ws),
            Err(_) => {
                let key = workspace_path_key(&normalized_root);
                if key.is_empty() { None } else { find_workspace_by_path_key(&store, &key).await? }
            }
        };

        let res = if let Some(ws) = matched_ws {
            let (state, _cmd_rx) = AppState::new(store.clone());
            prune_workspace_stale_worktrees(&state, &ws.id, dry_run, include_checkpoints).await?
        } else {
            tracing::warn!(
                workspace = %repo_root.display(),
                db = %db.display(),
                "workspace not registered in SQLite store; pruning using repository inspection only"
            );
            WorktreeManager::new()
                .prune_stale_worktrees(&repo_root, &HashSet::new(), &HashSet::new(), dry_run)
                .await?
        };
        store.shutdown_checkpoint().await;
        store.pool().close().await;
        res
    } else {
        tracing::warn!(
            db = %db.display(),
            "SQLite database not found; pruning using repository inspection only"
        );
        WorktreeManager::new()
            .prune_stale_worktrees(&repo_root, &HashSet::new(), &HashSet::new(), dry_run)
            .await?
    };

    let verb = if report.dry_run { "Would remove" } else { "Removed" };
    println!(
        "{verb} {} worktree(s), {} branch(es), {} empty run dir(s); skipped {} protected item(s) (git_pruned={}).",
        report.removed_worktrees.len(),
        report.removed_branches.len(),
        report.removed_empty_run_dirs.len(),
        report.skipped_protected.len(),
        report.git_pruned,
    );
    for wt in &report.removed_worktrees {
        println!("  [worktree] {}", wt.display());
    }
    for br in &report.removed_branches {
        println!("  [branch]   {br}");
    }
    for dir in &report.removed_empty_run_dirs {
        println!("  [run-dir]  {}", dir.display());
    }
    for protected in &report.skipped_protected {
        let label = protected
            .branch
            .as_deref()
            .or_else(|| protected.worktree_path.as_ref().and_then(|p| p.to_str()))
            .unwrap_or("<unknown>");
        println!("  [protected] {label}");
    }
    for err in &report.errors {
        eprintln!("  [error] {err}");
    }

    Ok(())
}
