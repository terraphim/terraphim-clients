//! The MCP server: `terraphim_mcp` over the built-in `terraphim_tools`
//! registry.
//!
//! The host adds, through `terraphim_mcp`'s protocol-free hooks:
//!
//! - Terraphim documents as `terraphim://<id>` resources
//!   ([`DocumentResources`]), which also makes `initialize` declare the
//!   `resources` capability;
//! - the `agent_*` tools over an explicit [`AgentStore`], registered after the
//!   built-in tools and listed with output schemas and annotations, only when
//!   the host passes a store. Without one, every `agent_*` call is refused
//!   with [`AGENT_TOOLS_DISABLED`](terraphim_mcp::server::startup::AGENT_TOOLS_DISABLED);
//!   with one, an unknown `agent_*` name is "Unknown agent tool". Both are
//!   invalid params (-32602).

use std::sync::Arc;

use terraphim_agent::agent_store::AgentStore;
use terraphim_config::Config;
use terraphim_mcp::server::startup::{self, AgentToolsDisabled, StartupError};
use terraphim_mcp::server::{AnnotationPolicy, McpServer};
use terraphim_tools::RegistryError;

use crate::agent_tools;
use crate::resources::DocumentResources;

/// The name the server's own tools carry in the `mcp_tool_search` catalogue.
const SERVER_NAME: &str = "terraphim_mcp_server";

/// Building the server failed.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The configuration state could not be built.
    #[error(transparent)]
    Startup(#[from] StartupError),
    /// An `agent_*` tool could not be registered.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// Build the `terraphim_mcp_server` MCP server over `config`: the built-in
/// registry with the selected role's path scorer, the server's own tools as
/// the `mcp_tool_search` catalogue, the selected role's autocomplete index
/// built up front, and Terraphim documents as resources. With `agent_store`,
/// the `agent_*` tools are listed and run against it; without, they are
/// refused.
///
/// Serve the result with [`McpServer::serve_stdio`] or
/// [`McpServer::http_router`].
pub async fn build_server(
    config: Config,
    version: &str,
    agent_store: Option<AgentStore>,
) -> Result<McpServer, BuildError> {
    // The catalogue is built here, before the agent tools are registered.
    let (mut registry, mut ctx) = startup::builtin_tools(config, SERVER_NAME).await?;
    let config_state = Arc::clone(
        ctx.config_state()
            .expect("builtin_tools attaches the configuration state"),
    );
    let has_store = agent_store.is_some();
    if let Some(store) = agent_store {
        for tool in agent_tools::tools(Arc::new(tokio::sync::Mutex::new(store))) {
            registry.register_arc(tool)?;
        }
        ctx = ctx.grant(agent_tools::CAPABILITY);
    }
    let builder = McpServer::builder(registry, ctx)
        .identity(startup::mcp_server_identity(version))
        // terraphim_mcp_server has never listed annotations for the built-in
        // tools; the agent tools carry theirs.
        .annotation_policy(AnnotationPolicy::only(agent_tools::NAMES))
        .resources(DocumentResources::new(config_state));
    let builder = if has_store {
        builder.gate(agent_tools::UnknownAgentTool)
    } else {
        builder.gate(AgentToolsDisabled)
    };
    Ok(builder.build())
}

#[cfg(test)]
#[path = "../tests/support/json_rpc.rs"]
mod json_rpc;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use terraphim_tools::{Content, ToolContext, ToolOutput, ToolRegistry};
    use tokio::{io, sync::Mutex};

    use super::{
        AgentStore, McpServer, agent_tools,
        json_rpc::{RpcError, Session},
    };

    #[test]
    fn outputs_keep_every_content_item_and_the_error_flag() {
        let output = ToolOutput {
            content: vec![
                Content::text("summary"),
                Content::resource("terraphim://doc", "body"),
            ],
            is_error: Some(true),
            structured_content: None,
        };
        let result = serde_json::to_value(output).unwrap();
        assert_eq!(result["isError"].as_bool(), Some(true));
        let content = result["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["text"], "summary");
        assert!(content[1]["resource"].is_object());
    }

    #[tokio::test]
    async fn registry_errors_keep_their_json_rpc_codes() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(AgentStore::open(root.path()).unwrap()));
        let mut registry = ToolRegistry::with_builtin_tools();
        for tool in agent_tools::tools(store) {
            registry.register_arc(tool).unwrap();
        }
        let server = McpServer::builder(registry, ToolContext::new()).build();
        let (client_stream, server_stream) = io::duplex(4096);
        let (server_reader, server_writer) = io::split(server_stream);
        let task = tokio::spawn(server.serve_io(server_reader, server_writer));
        let (reader, writer) = io::split(client_stream);
        let mut client = Session::connect(reader, writer).await.unwrap();

        async fn code(
            client: &mut Session<io::ReadHalf<io::DuplexStream>, io::WriteHalf<io::DuplexStream>>,
            name: &str,
            arguments: Value,
        ) -> i64 {
            let error = client
                .request("tools/call", json!({"name": name, "arguments": arguments}))
                .await
                .unwrap_err();
            error.downcast_ref::<RpcError>().unwrap().0["code"]
                .as_i64()
                .unwrap()
        }

        assert_eq!(
            code(&mut client, "autocomplete_terms", json!({})).await,
            -32602
        );
        assert_eq!(code(&mut client, "unknown_tool", json!({})).await, -32601);
        assert_eq!(
            code(&mut client, "search", json!({"query": "x"})).await,
            -32603
        );
        assert_eq!(
            code(&mut client, "agent_memory_list", json!({})).await,
            -32600
        );

        drop(client);
        task.await.unwrap().unwrap();
    }
}
