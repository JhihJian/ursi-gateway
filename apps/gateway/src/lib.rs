//! The respan-gateway application, as a library: its configuration
//! ([`Config`]) and the HTTP application composed from it ([`App`]), for
//! the `respan-gateway` binary and any host that embeds it.
//!
//! ```no_run
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use respan_gateway::{App, Config};
//! let app = App::new(Config::discover(None)?)?;
//! // Its providers' lists, which price and route the first calls.
//! app.listed().await;
//! let listener = tokio::net::TcpListener::bind(app.listen()).await?;
//! println!("{}", app.banner(listener.local_addr()?));
//! app.serve(listener, respan_gateway::shutdown_signal()).await?;
//! # Ok(()) }
//! ```
//!
//! A custom gateway, with plugins of its own, builds its own
//! `respan_gateway_core::Gateway` instead.

mod admin;
mod app;
mod auth;
mod cli;
mod compose;
mod config;
mod formats;
mod history;
mod init;
mod logging;
mod mcp;
mod mcp_login;
mod mcp_oauth;
mod mcp_tools;
mod models;
mod network;
mod redact;
mod report;
mod requests;
mod rules;
mod tool_loop;
mod vendors;

pub use app::{App, DEFAULT_LISTEN, ReloadError, Reloaded, shutdown_signal};
pub use auth::Trusted;
pub use cli::{execute, run};
pub use config::{
    Auth, Commit, Config, DEFAULT_FILE, EntryRates, Pick, PluginsConfig, Price, PricingConfig,
    ProviderConfig, ProxyVendor, Rates, RequestLogConfig, RouteConfig, RouteTarget, RouteWhen,
    RoutingConfig, Source, no_keys_message,
};
pub use init::starter_config;
pub use logging::LogFormat;
pub use mcp::McpConfig;
pub use mcp_oauth::OAuthConfig;
pub use network::{NetworkConfig, Proxy};

/// This binary's version, `<本分支版本>U<上游版本>`：`U` 前是本分支的版本，
/// `U` 后是已同步的上游 `respan-gateway` 版本（规则见仓库根的 AGENTS.md）。
pub const VERSION: &str = "0.0.3U0.4.0";

/// A configuration that cannot be read or composed: what is wrong, and
/// where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<respan_gateway_core::Fault> for Error {
    fn from(fault: respan_gateway_core::Fault) -> Self {
        Self::new(fault.message())
    }
}
