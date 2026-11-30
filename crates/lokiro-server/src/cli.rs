//! Command-line interface definition for the `lokiro` binary (`clap`).

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Lokiro multi-agent control plane, MCP hub, and CLI tools.
#[derive(Debug, Parser)]
#[command(name = "lokiro", version, about = "Lokiro multi-agent orchestration control plane")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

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

    /// Run an MCP stdio bridge connected to a Lokiro hub or local SQLite database.
    McpStdio {
        /// URL of the running Lokiro control plane hub.
        #[arg(long, alias = "server-url", default_value = "http://127.0.0.1:7420")]
        hub: String,

        /// Path to the SQLite WAL database file for direct local access.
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
}
