//! Official `rmcp` MCP server, 17-tool/3-resource router, and HTTP/stdio transports for Lokiro.

pub mod proxy;
pub mod resources;
pub mod server;
pub mod tools;

pub use lokiro_core::{LokiroError, LokiroResult};
pub use proxy::{run_stdio_proxy, run_stdio_proxy_io};
pub use server::{
    LokiroMcpServer, build_streamable_http_service, build_streamable_http_service_with_managers,
    run_stdio_server,
};
