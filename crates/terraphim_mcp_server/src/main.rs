//! ## Logging and OpenDAL Warning Messages
//!
//! This server uses OpenDAL library for storage operations. You may see
//! WARN-level messages about "NotFound" errors when reading configuration files:
//! ```text
//! [WARN  opendal::services] service=memory name=0x... path=embedded_config.json: read failed NotFound (permanent)
//! ```
//!
//! These messages are **expected and harmless** - they occur when OpenDAL attempts
//! to read configuration files that don't exist yet. The system correctly falls back
//! to default values and continues normal operation.
//!
//! ### Why These Warnings Appear
//!
//! OpenDAL has an internal `LoggingLayer` that logs directly to the Rust `log` crate.
//! This logging is independent of application logging configuration and occurs before
//! our tracing setup takes effect.
//!
//! ### Suppressing These Warnings
//!
//! If you want cleaner logs (without these expected warnings), you can set the
//! `RUST_LOG` environment variable:
//!
//! ```bash
//! # Option 1: Suppress all warnings (includes real ones)
//! RUST_LOG=error terraphim-mcp-server
//!
//! # Option 2: Suppress OpenDAL-specific warnings
//! RUST_LOG="opendal=error" terraphim-mcp-server
//!
//! # Option 3: Use quieter mode
//! RUST_LOG=warn terraphim-mcp-server
//! ```

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use terraphim_mcp::server::startup::{self, ConfigProfile as StartupProfile};
use terraphim_mcp_server::{HttpConfig, McpServer};
use tokio_util::sync::CancellationToken;
use tracing::{Level, info};

/// Where the streamable HTTP transport mounts the MCP endpoint.
const MCP_PATH: &str = "/mcp";

#[derive(Parser, Debug)]
#[command(name = "terraphim_mcp_server")]
#[command(about = "Terraphim MCP server with configurable profile")]
#[command(version)]
struct Args {
    /// Configuration profile to use
    #[arg(short, long, value_enum, default_value_t = ConfigProfile::Desktop)]
    profile: ConfigProfile,

    /// Enable verbose logging (INFO level instead of WARN)
    #[arg(short, long)]
    verbose: bool,

    /// Serve over HTTP instead of stdio. The legacy SSE transport no longer
    /// exists (rmcp 3), so this serves MCP streamable HTTP at `/mcp`, with a
    /// readiness probe at `/health`.
    #[arg(long, default_value_t = false)]
    sse: bool,

    /// HTTP bind address (when --sse)
    #[arg(long, default_value = "127.0.0.1:8000")]
    bind: String,

    /// Directory in which to discover the project `.terraphim/` config
    /// (defaults to the current working directory). Useful for MCP clients,
    /// such as Zed context servers, that cannot pass the project root.
    #[arg(long, value_name = "DIR")]
    config_dir: Option<PathBuf>,

    /// Explicit absolute local root for agent memory/learning tools (stdio only).
    /// Overrides no environment or role; omit to keep all agent tools disabled.
    #[arg(long, value_name = "DIR", conflicts_with = "sse")]
    agent_data_dir: Option<PathBuf>,
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, ValueEnum, Debug)]
enum ConfigProfile {
    /// Use desktop configuration (Terraphim Engineer role with local KG)
    Desktop,
    /// Use server configuration (Default role without KG)
    Server,
}

impl From<ConfigProfile> for StartupProfile {
    fn from(profile: ConfigProfile) -> Self {
        match profile {
            ConfigProfile::Desktop => StartupProfile::Desktop,
            ConfigProfile::Server => StartupProfile::Server,
        }
    }
}

/// The streamable HTTP settings for a server bound to `bind`: the MCP endpoint
/// at [`MCP_PATH`], and the loopback `Host` allow-list for a loopback address
/// (it guards against DNS rebinding). Any other address has to answer to its
/// own names, so there the list is empty, which turns the check off.
fn http_config(bind: &SocketAddr) -> HttpConfig {
    let mut config = HttpConfig {
        path: MCP_PATH.to_owned(),
        ..HttpConfig::default()
    };
    if !bind.ip().is_loopback() {
        config.allowed_hosts.clear();
    }
    config
}

async fn serve_http(server: McpServer, bind: &str) -> Result<()> {
    let bind: SocketAddr = bind
        .parse()
        .with_context(|| format!("Invalid bind address '{bind}'"))?;
    let started = std::time::Instant::now();
    let shutdown = CancellationToken::new();
    // Readiness probe: GET /health returns
    // {"status":"ok","transport":"streamable-http","uptime_secs":N}.
    let router = server
        .http_router(&http_config(&bind), shutdown.child_token())
        .route(
            "/health",
            axum::routing::get(move || async move { axum::Json(health_body(started)) }),
        );
    let listener = tokio::net::TcpListener::bind(bind).await?;
    info!(
        "Serving MCP streamable HTTP on http://{}{MCP_PATH}",
        listener.local_addr()?
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            if let Err(e) = tokio::signal::ctrl_c().await {
                tracing::error!("Failed to listen for ctrl+c: {e}");
            }
            shutdown.cancel();
        })
        .await?;
    Ok(())
}

fn health_body(started: std::time::Instant) -> serde_json::Value {
    serde_json::json!({
        "status": "ok",
        "transport": "streamable-http",
        "uptime_secs": started.elapsed().as_secs()
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let args = Args::parse();

    let level = if args.verbose {
        Level::DEBUG
    } else {
        Level::INFO
    };
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env().add_directive(level.into()),
        );
    if args.sse {
        // HTTP mode keeps timestamps in its logs and writes them to stdout.
        subscriber.init();
    } else {
        // Stdio mode: logs go to stderr so stdout carries only JSON-RPC.
        subscriber
            .without_time()
            .with_writer(std::io::stderr)
            .init();
    }

    info!("Starting Terraphim MCP Server...");
    info!("Args: {:?}", args);

    // Priority: project .terraphim/ config > hardcoded profile.
    let config = startup::resolve_config(args.profile.into(), args.config_dir.as_deref())?;
    let agent_store = args
        .agent_data_dir
        .as_deref()
        .map(terraphim_agent::agent_store::AgentStore::open)
        .transpose()?;
    let server =
        terraphim_mcp_server::build_server(config, env!("CARGO_PKG_VERSION"), agent_store).await?;

    if args.sse {
        serve_http(server, &args.bind).await
    } else {
        info!("Starting stdio server");
        server.serve_stdio().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use terraphim_types::RoleName;

    fn write_role(dir: &Path, file: &str, name: &str) {
        std::fs::write(
            dir.join(file),
            format!(
                r#"{{"shortname":"{name}","name":"{name}","relevance_function":"title-scorer","terraphim_it":false,"theme":"default","haystacks":[]}}"#
            ),
        )
        .unwrap();
    }

    fn resolve(dir: &Path) -> Result<terraphim_config::Config, startup::StartupError> {
        startup::resolve_config(ConfigProfile::Server.into(), Some(dir))
    }

    #[test]
    fn config_dir_flag_is_parsed() {
        let args = Args::try_parse_from(["terraphim_mcp_server", "--config-dir", "/some/project"])
            .unwrap();
        assert_eq!(args.config_dir, Some(PathBuf::from("/some/project")));

        let args = Args::try_parse_from(["terraphim_mcp_server"]).unwrap();
        assert_eq!(args.config_dir, None);
    }

    #[test]
    fn sse_flag_keeps_its_name_and_conflicts_with_agent_data_dir() {
        let args = Args::try_parse_from(["terraphim_mcp_server", "--sse"]).unwrap();
        assert!(args.sse);
        assert_eq!(args.bind, "127.0.0.1:8000");

        let err = Args::try_parse_from([
            "terraphim_mcp_server",
            "--sse",
            "--agent-data-dir",
            "/tmp/store",
        ])
        .unwrap_err();
        assert!(err.to_string().contains("cannot be used"), "{err}");
    }

    #[test]
    fn loopback_binds_keep_the_host_check() {
        let hosts = |bind: &str| http_config(&bind.parse().unwrap()).allowed_hosts;
        assert_eq!(hosts("127.0.0.1:8000"), HttpConfig::default().allowed_hosts);
        assert_eq!(hosts("[::1]:8000"), HttpConfig::default().allowed_hosts);
        assert!(hosts("0.0.0.0:8000").is_empty());
        assert_eq!(
            http_config(&"127.0.0.1:8000".parse().unwrap()).path,
            MCP_PATH
        );
    }

    #[test]
    fn health_response_body_has_required_fields() {
        let body = health_body(std::time::Instant::now());
        assert_eq!(body["status"], "ok");
        assert_eq!(body["transport"], "streamable-http");
        assert!(body["uptime_secs"].is_number());
    }

    #[test]
    fn resolve_config_uses_project_config_from_config_dir() {
        let temp = tempfile::tempdir().unwrap();
        let tp = temp.path().join(".terraphim");
        std::fs::create_dir_all(&tp).unwrap();
        write_role(&tp, "role-zedproject.json", "ZedProject");

        let config = resolve(temp.path()).unwrap();

        assert!(config.roles.contains_key(&RoleName::new("zedproject")));
        assert_eq!(config.selected_role, RoleName::new("zedproject"));
        assert_eq!(config.default_role, RoleName::new("zedproject"));
    }

    #[test]
    fn resolve_config_discovers_from_subdirectory_of_config_dir() {
        let temp = tempfile::tempdir().unwrap();
        let tp = temp.path().join(".terraphim");
        std::fs::create_dir_all(&tp).unwrap();
        write_role(&tp, "role-zedproject.json", "ZedProject");
        let sub = temp.path().join("src");
        std::fs::create_dir_all(&sub).unwrap();

        let config = resolve(&sub).unwrap();

        assert!(config.roles.contains_key(&RoleName::new("zedproject")));
    }

    #[test]
    fn resolve_config_errors_on_malformed_project_config_with_config_dir() {
        let temp = tempfile::tempdir().unwrap();
        let tp = temp.path().join(".terraphim");
        std::fs::create_dir_all(&tp).unwrap();
        std::fs::write(tp.join("role-broken.json"), "{ not json").unwrap();

        let err = resolve(temp.path()).unwrap_err();

        assert!(
            err.to_string()
                .contains("Failed to load project configuration")
        );
    }
}
