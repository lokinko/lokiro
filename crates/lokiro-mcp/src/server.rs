//! `LokiroMcpServer` state, `ServerHandler` implementation, and transport builders.

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{
    CallToolResult, ErrorCode, Implementation, ListResourceTemplatesResult, ListResourcesResult,
    PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, ServerCapabilities,
    ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::io::stdio;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use rmcp::{ErrorData as McpError, ServerHandler, serve_server, tool_handler};
use serde::Serialize;

use lokiro_core::LokiroError;
use lokiro_runtime::{LeaseManager, WorktreeManager};
use lokiro_store::Store;

use crate::resources;

/// Official `rmcp` MCP server exposing Lokiro's 17 coordination tools and 3 resources.
#[derive(Clone)]
pub struct LokiroMcpServer {
    pub store: Store,
    pub worktree_mgr: Arc<WorktreeManager>,
    pub lease_mgr: Arc<LeaseManager>,
    pub(crate) tool_router: ToolRouter<Self>,
}

impl LokiroMcpServer {
    /// Creates a new [`LokiroMcpServer`] with explicit runtime managers.
    pub fn new(
        store: Store,
        worktree_mgr: Arc<WorktreeManager>,
        lease_mgr: Arc<LeaseManager>,
    ) -> Self {
        Self {
            store,
            worktree_mgr,
            lease_mgr,
            tool_router: Self::tool_router(),
        }
    }

    /// Creates a new [`LokiroMcpServer`] backed by `store` and default runtime managers.
    pub fn from_store(store: Store) -> Self {
        Self::new(
            store,
            Arc::new(WorktreeManager::new()),
            Arc::new(LeaseManager::new()),
        )
    }

    /// Returns a reference to the compiled `ToolRouter` for inspection and testing.
    pub fn router(&self) -> &ToolRouter<Self> {
        &self.tool_router
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LokiroMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            "lokiro-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(
            "Lokiro MCP server for bounded multi-agent task execution, Master Context \
             governance, scoped discussions, HITL approvals, and file lease coordination.",
        )
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        resources::list_resources(&self.store)
            .await
            .map_err(map_lokiro_err)
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(resources::list_resource_templates())
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        resources::read_resource(&self.store, &request.uri)
            .await
            .map(Into::into)
    }
}

/// Builds a Streamable HTTP Tower/Axum-compatible MCP service mounted at `/mcp`.
pub fn build_streamable_http_service(
    store: lokiro_store::Store,
) -> StreamableHttpService<LokiroMcpServer, LocalSessionManager> {
    build_streamable_http_service_with_managers(
        store,
        Arc::new(WorktreeManager::new()),
        Arc::new(LeaseManager::new()),
    )
}

/// Builds a Streamable HTTP MCP service sharing existing [`WorktreeManager`] and [`LeaseManager`].
pub fn build_streamable_http_service_with_managers(
    store: Store,
    worktree_mgr: Arc<WorktreeManager>,
    lease_mgr: Arc<LeaseManager>,
) -> StreamableHttpService<LokiroMcpServer, LocalSessionManager> {
    StreamableHttpService::new(
        move || {
            Ok(LokiroMcpServer::new(
                store.clone(),
                Arc::clone(&worktree_mgr),
                Arc::clone(&lease_mgr),
            ))
        },
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    )
}

/// Runs the Lokiro MCP server directly over process `stdin`/`stdout`.
pub async fn run_stdio_server(store: lokiro_store::Store) -> anyhow::Result<()> {
    let server = LokiroMcpServer::from_store(store);
    let running = serve_server(server, stdio()).await?;
    let _quit_reason = running.waiting().await?;
    Ok(())
}

pub(crate) fn ok_json<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
    let json_val = serde_json::to_value(value).map_err(|err| {
        McpError::internal_error(format!("failed to serialize tool response: {err}"), None)
    })?;
    Ok(CallToolResult::structured(json_val))
}

pub(crate) fn map_lokiro_err(err: LokiroError) -> McpError {
    let kind = match &err {
        LokiroError::NotFound(_) => "not_found",
        LokiroError::Conflict(_) => "conflict",
        LokiroError::Validation(_) => "validation",
        LokiroError::CycleDetected(_) => "cycle_detected",
        LokiroError::LeaseDenied(_) => "lease_denied",
        LokiroError::PolicyViolation(_) => "policy_violation",
        LokiroError::ApprovalRequired(_) => "approval_required",
        LokiroError::Storage(_) => "storage",
        LokiroError::Runtime(_) => "runtime",
        LokiroError::Internal(_) => "internal",
    };
    let code = match &err {
        LokiroError::NotFound(_) => ErrorCode::RESOURCE_NOT_FOUND,
        LokiroError::Validation(_) | LokiroError::CycleDetected(_) => ErrorCode::INVALID_PARAMS,
        LokiroError::Conflict(_)
        | LokiroError::LeaseDenied(_)
        | LokiroError::PolicyViolation(_)
        | LokiroError::ApprovalRequired(_) => ErrorCode::INVALID_REQUEST,
        LokiroError::Storage(_) | LokiroError::Runtime(_) | LokiroError::Internal(_) => {
            ErrorCode::INTERNAL_ERROR
        }
    };
    McpError::new(
        code,
        err.to_string(),
        Some(serde_json::json!({
            "error_kind": kind,
            "message": err.to_string(),
        })),
    )
}
