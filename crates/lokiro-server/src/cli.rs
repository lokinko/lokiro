//! Command-line interface definition for the `lokiro` binary (`clap`).

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Lokiro multi-agent control plane, MCP hub, and CLI tools.
#[derive(Debug, Parser)]
#[command(name = "lokiro", version, about = "Lokiro multi-agent orchestration control plane")]
pub struct Cli { #[command(subcommand)] pub command: Commands }

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Start the Lokiro HTTP/WebSocket control plane, MCP server, and Web UI.
    Serve {
        /// TCP port to listen on.
        #[arg(long, default_value_t = 7420)]
        port: u16,

        /// Bind host address.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,

        /// Path to the SQLite WAL database file.
        #[arg(long, default_value = ".lokiro/lokiro.db")]
        db: PathBuf,

        /// Path to the built frontend static directory (`web/dist`).
        #[arg(long, default_value = "web/dist")]
        web_dir: PathBuf,
    },

    /// Run an MCP stdio bridge connected to a Lokiro hub (`--hub`) or direct local SQLite (`--db`).
    McpStdio {
        /// URL of the running Lokiro control plane hub (enables stdio-to-HTTP proxy mode).
        #[arg(long, alias = "server-url")]
        hub: Option<String>,

        /// Path to the SQLite WAL database file for direct local access when `--hub` is omitted.
        #[arg(long, default_value = ".lokiro/lokiro.db")]
        db: PathBuf,
    },

    /// Generate `.agents/mcp_config.json` for Antigravity IDE and print `codex mcp add` wiring.
    InitConnectors {
        /// Workspace root path where `.agents/mcp_config.json` will be written.
        #[arg(long, default_value = ".")]
        workspace: PathBuf,

        /// Port where `lokiro serve` listens.
        #[arg(long, default_value_t = 7420)]
        port: u16,
    },

    /// Inspect and prune stale Lokiro Git worktrees, empty run directories, and orphaned `lokiro/*` branches.
    PruneWorktrees {
        /// Workspace root path (or registered workspace ID) whose `.lokiro/worktrees/` should be pruned.
        #[arg(long, default_value = ".")]
        workspace: PathBuf,

        /// Path to the SQLite WAL database file used to protect active runs and checkpoints.
        #[arg(long, default_value = ".lokiro/lokiro.db")]
        db: PathBuf,

        /// Preview what would be removed without deleting any directories or branches.
        #[arg(long, default_value_t = false)]
        dry_run: bool,

        /// Also prune preserved checkpoint worktrees from terminal runs (active runs stay protected).
        #[arg(long, default_value_t = false)]
        include_checkpoints: bool,
    },
}
