//! Admin MCP endpoint (`/mcp`) over mcp-host's Streamable HTTP service, sharing the main
//! rama listener. Read-only tools over the same state `/status` renders.
//!
//! Auth: on a loopback listener MCP runs in localhost-only mode and a token is optional.
//! On any other address a bearer token from `mcp.token_env` is mandatory.

use std::net::SocketAddr;
use std::sync::Arc;

use mcp_host::prelude::*;
use mcp_host::transport::http::{HttpBearerAuthConfig, HttpTransportConfig, McpHttpService};

use crate::config::McpConfig;
use crate::server::App;

#[cfg(feature = "chaos")]
mod chaos;
mod diagnose;
mod tools;

/// Tool receiver: every tool reads through the shared `App`.
pub struct Tools {
    app: Arc<App>,
}

#[derive(Debug, thiserror::Error)]
pub enum McpSetupError {
    #[error(
        "listening on {0} requires a bearer token in ${1} for /mcp (or set mcp.enabled = false)"
    )]
    TokenRequired(SocketAddr, String),
    #[error("invalid MCP bearer token in ${0}")]
    BadToken(String, #[source] mcp_host::transport::http::HttpBearerAuthConfigError),
    #[error("starting MCP service")]
    Transport(#[from] mcp_host::transport::http::HttpTransportError),
    #[error("building MCP tool router")]
    Router(#[from] AppsError),
    #[error("registering MCP tools")]
    Registration(#[from] RegistrationError),
    #[error("building the diagnose_layer tree")]
    Tree(#[from] mcp_host::bt::BuildError),
    #[error("registering diagnose_layer")]
    TreeRegistration(#[from] ToolRegistrationError),
}

/// Must run inside the Tokio runtime: the service spawns session tasks.
pub fn service(
    app: Arc<App>,
    config: &McpConfig,
    listen: SocketAddr,
) -> Result<McpHttpService, McpSetupError> {
    let token = std::env::var(&config.token_env).ok().filter(|t| !t.is_empty());
    let loopback = listen.ip().is_loopback();
    let bearer_auth = match (token, loopback) {
        (Some(token), _) => Some(
            HttpBearerAuthConfig::new(token, "admin")
                .map_err(|e| McpSetupError::BadToken(config.token_env.clone(), e))?
                .into(),
        ),
        (None, true) => None,
        (None, false) => {
            return Err(McpSetupError::TokenRequired(listen, config.token_env.clone()));
        }
    };

    let server = Server::builder("planisphere", env!("CARGO_PKG_VERSION"))
        .with_title("planisphere map server")
        .with_instructions(
            "Introspection of a planisphere PostGIS map server: health, layers (PostgreSQL tile \
             functions), their SQL source, live tile probes, and catalog reload.",
        )
        .with_tools(false)
        .build();
    #[cfg(feature = "chaos")]
    server.register_router(
        chaos::ChaosTools::router()?,
        Arc::new(chaos::ChaosTools { app: Arc::clone(&app) }),
    )?;
    server.register_router(Tools::router()?, Arc::new(Tools { app }))?;
    server.tool_registry().register(diagnose::tool()?)?;

    let transport = HttpTransportConfig {
        endpoint: "/mcp".to_owned(),
        localhost_only: loopback,
        bearer_auth,
        ..HttpTransportConfig::default()
    };
    Ok(McpHttpService::new(Arc::new(server), transport)?)
}
