//! Typed views over the stdio responses used by the resource tests.

#[path = "wire.rs"]
mod wire;

use anyhow::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;
use wire::WireClient;

pub struct Client(WireClient);

impl Client {
    pub async fn spawn(command: Command) -> Result<Self> {
        Ok(Self(WireClient::spawn(command).await?))
    }

    pub async fn call_tool(&self, name: &str, args: Value) -> Result<ToolOutput> {
        let params = json!({"name": name, "arguments": args});
        Ok(serde_json::from_value(
            self.0.request("tools/call", params).await?,
        )?)
    }

    pub async fn list_resources(&self) -> Result<Resources> {
        Ok(serde_json::from_value(
            self.0.request("resources/list", json!({})).await?,
        )?)
    }

    pub async fn read_resource(&self, uri: String) -> Result<ResourceResult> {
        Ok(serde_json::from_value(
            self.0
                .request("resources/read", json!({"uri": uri}))
                .await?,
        )?)
    }

    pub async fn cancel(self) -> Result<()> {
        self.0.cancel().await
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutput {
    pub content: Vec<Content>,
    pub is_error: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Content {
    Resource {
        resource: ResourceContents,
    },
    #[serde(other)]
    Other,
}

impl Content {
    pub fn as_resource(&self) -> Option<&ResourceContents> {
        match self {
            Self::Resource { resource } => Some(resource),
            Self::Other => None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ResourceContents {
    Text {
        text: String,
    },
    Blob {
        // integration_test checks the data. mcp_rolegraph_validation_test
        // checks its kind. A test-support crate would compile the view once.
        #[allow(dead_code)]
        blob: String,
    },
}

#[derive(Debug, Deserialize)]
pub struct Resources {
    pub resources: Vec<ResourceInfo>,
}

#[derive(Debug, Deserialize)]
pub struct ResourceInfo {
    // mcp_rolegraph_validation_test reads names. integration_test only uses
    // the URI. A test-support crate would compile the view once.
    #[allow(dead_code)]
    pub name: String,
    pub uri: String,
}

#[derive(Debug, Deserialize)]
pub struct ResourceResult {
    pub contents: Vec<ResourceContents>,
}
