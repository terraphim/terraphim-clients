//! The published MCP client, with a registry scoped to one test connection.

use std::sync::Arc;

use anyhow::Result;
use serde_json::Value;
use terraphim_mcp::client::{McpClient, external_capability};
use terraphim_tools::{ToolContext, ToolOutput, ToolRegistry};
use tokio::process::Command;

const LABEL: &str = "local-test-server";

#[derive(Clone)]
pub struct Client {
    registry: Arc<ToolRegistry>,
    context: ToolContext,
}

impl Client {
    pub async fn spawn(command: Command) -> Result<Self> {
        let client = McpClient::spawn(LABEL, command).await?;
        let mut registry = ToolRegistry::new();
        client.register_tools(&mut registry, "").await?;
        Ok(Self {
            registry: Arc::new(registry),
            context: ToolContext::new().grant(external_capability(LABEL)),
        })
    }

    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<ToolOutput> {
        Ok(self.registry.call(name, arguments, &self.context).await?)
    }

    // test_mcp_role_contract and test_mcp_fixes_validation read the registry.
    // The other test binaries compile this module separately. A test-support
    // crate would share the same compiled method between the binaries.
    #[allow(dead_code)]
    pub fn registry(&self) -> &ToolRegistry {
        &self.registry
    }
}
