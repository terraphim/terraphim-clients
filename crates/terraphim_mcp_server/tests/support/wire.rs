//! Stdio probe for resource operations and unmodified tool metadata, which
//! the published registry client does not expose.

use std::process::Stdio;

#[path = "json_rpc.rs"]
mod json_rpc;

use anyhow::{Context, Result};
use json_rpc::Session;
use serde_json::Value;
use tokio::{
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

pub struct WireClient {
    child: Child,
    streams: Mutex<Session<ChildStdout, ChildStdin>>,
}

impl WireClient {
    pub async fn spawn(mut command: Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let streams = Session::connect(
            child.stdout.take().context("server stdout")?,
            child.stdin.take().context("server stdin")?,
        )
        .await?;
        Ok(Self {
            child,
            streams: Mutex::new(streams),
        })
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        self.streams.lock().await.request(method, params).await
    }

    pub async fn cancel(mut self) -> Result<()> {
        self.child.kill().await?;
        Ok(())
    }
}
