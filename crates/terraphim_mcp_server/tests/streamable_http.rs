//! Spawn the real `terraphim_mcp_server` binary with `--sse`, which serves MCP
//! streamable HTTP at `/mcp` (rmcp 3 has no legacy SSE transport), and drive
//! `initialize`, `tools/list` and `tools/call` over a loopback port.
//!
//! The client is plain JSON-RPC over HTTP, so the test checks the wire format
//! rather than one client library's reading of it. Hermetic like
//! `test_tools_list.rs`: the server runs in a temporary working directory
//! with the `server` profile. Refs terraphim/terraphim-ai#3633.

mod support;

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use support::{apply_hermetic_env, create_hermetic_root, mcp_server_binary};

/// How long the server may take to build its configuration and bind.
const STARTUP_DEADLINE: Duration = Duration::from_secs(60);

/// The spawned server, killed on drop, with its log kept for failure messages.
struct Server {
    child: Child,
    log: Arc<Mutex<String>>,
    base: String,
}

impl Server {
    fn start(root: &std::path::Path) -> Result<Self> {
        // Ask the OS for a free loopback port, then hand it to the server.
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let mut command = Command::new(mcp_server_binary()?);
        command
            .args(["--profile", "server", "--sse", "--bind"])
            .arg(format!("127.0.0.1:{port}"))
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_hermetic_env(&mut command, root)?;
        let mut child = command.spawn().context("start MCP server")?;
        // HTTP mode logs to stdout; drain both pipes so neither fills.
        let log = Arc::new(Mutex::new(String::new()));
        for pipe in [
            Box::new(child.stdout.take().expect("stdout")) as Box<dyn std::io::Read + Send>,
            Box::new(child.stderr.take().expect("stderr")),
        ] {
            let log = Arc::clone(&log);
            thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    let mut log = log.lock().expect("log mutex");
                    log.push_str(&line);
                    log.push('\n');
                }
            });
        }
        Ok(Self {
            child,
            log,
            base: format!("http://127.0.0.1:{port}"),
        })
    }

    fn log(&self) -> String {
        self.log.lock().expect("log mutex").clone()
    }

    /// Poll `/health` until the server answers or exits.
    async fn wait_ready(&mut self, http: &reqwest::Client) -> Result<Value> {
        let deadline = Instant::now() + STARTUP_DEADLINE;
        loop {
            if let Some(status) = self.child.try_wait()? {
                bail!(
                    "server exited with {status} before it was ready:\n{}",
                    self.log()
                );
            }
            if let Ok(response) = http.get(format!("{}/health", self.base)).send().await {
                return Ok(response.error_for_status()?.json().await?);
            }
            if Instant::now() > deadline {
                bail!(
                    "server not ready after {STARTUP_DEADLINE:?}:\n{}",
                    self.log()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// One MCP session over streamable HTTP.
struct Session<'a> {
    http: &'a reqwest::Client,
    endpoint: String,
    session_id: Option<String>,
    protocol_version: Option<String>,
}

impl Session<'_> {
    async fn post(&self, body: &Value) -> Result<reqwest::Response> {
        let mut request = self
            .http
            .post(&self.endpoint)
            .header("Accept", "application/json, text/event-stream")
            .json(body);
        if let Some(id) = &self.session_id {
            request = request.header("Mcp-Session-Id", id);
        }
        if let Some(version) = &self.protocol_version {
            request = request.header("MCP-Protocol-Version", version);
        }
        Ok(request.send().await?)
    }

    /// Send a request and return its JSON-RPC response, read from a JSON body
    /// or from the `data:` events of an SSE body.
    async fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let response = self.post(&body).await?;
        let status = response.status();
        if let Some(session) = response.headers().get("mcp-session-id") {
            self.session_id = Some(session.to_str()?.to_owned());
        }
        let is_sse = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let text = response.text().await?;
        if !status.is_success() {
            bail!("{method} answered HTTP {status}: {text}");
        }
        if !is_sse {
            return Ok(serde_json::from_str(&text)?);
        }
        text.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|message| message["id"] == id)
            .with_context(|| format!("no response to {method} in the event stream: {text}"))
    }

    async fn notify(&self, method: &str) -> Result<()> {
        let response = self
            .post(&json!({"jsonrpc": "2.0", "method": method}))
            .await?;
        if !response.status().is_success() {
            bail!("{method} answered HTTP {}", response.status());
        }
        Ok(())
    }
}

#[tokio::test]
async fn initialize_list_and_call_over_streamable_http() -> Result<()> {
    let root = create_hermetic_root()?;
    // Real data for the tool call: a file the server must find.
    std::fs::write(root.join("streamable_needle.txt"), "found over HTTP\n")?;

    let http = reqwest::Client::new();
    let mut server = Server::start(&root)?;
    let health = server.wait_ready(&http).await?;
    assert_eq!(health["status"], "ok", "{health}");
    assert_eq!(health["transport"], "streamable-http", "{health}");

    let mut session = Session {
        http: &http,
        endpoint: format!("{}/mcp", server.base),
        session_id: None,
        protocol_version: None,
    };

    let init = session
        .request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "streamable-http-test", "version": "1.0.0"}
            }),
        )
        .await?;
    let result = &init["result"];
    assert_eq!(result["serverInfo"]["name"], "terraphim-mcp", "{init}");
    assert_eq!(
        result["capabilities"],
        json!({"tools": {}, "resources": {}}),
        "{init}"
    );
    assert!(session.session_id.is_some(), "no Mcp-Session-Id header");
    session.protocol_version = result["protocolVersion"].as_str().map(str::to_owned);
    session.notify("notifications/initialized").await?;

    let list = session.request(2, "tools/list", json!({})).await?;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .with_context(|| format!("tools/list has no tools: {list}"))?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in ["search", "terraphim_find_files", "terraphim_grep"] {
        assert!(names.contains(&expected), "{expected} missing: {names:?}");
    }
    // No --agent-data-dir: the agent tools stay off.
    assert!(
        !names.iter().any(|name| name.starts_with("agent_")),
        "{names:?}"
    );

    let call = session
        .request(
            3,
            "tools/call",
            json!({
                "name": "terraphim_find_files",
                "arguments": {"query": "streamable_needle", "path": root.to_string_lossy()}
            }),
        )
        .await?;
    let result = &call["result"];
    assert_ne!(result["isError"], true, "{call}");
    let texts: Vec<&str> = result["content"]
        .as_array()
        .with_context(|| format!("tools/call has no content: {call}"))?
        .iter()
        .filter_map(|item| item["text"].as_str())
        .collect();
    assert!(
        texts
            .iter()
            .any(|text| text.contains("streamable_needle.txt")),
        "the file is not in the result: {texts:?}"
    );
    Ok(())
}

#[tokio::test]
async fn loopback_server_refuses_a_foreign_host_header() -> Result<()> {
    let root = create_hermetic_root()?;
    let http = reqwest::Client::new();
    let mut server = Server::start(&root)?;
    server.wait_ready(&http).await?;

    // A DNS-rebinding page reaches the loopback port under its own name.
    let response = http
        .post(format!("{}/mcp", server.base))
        .header("Host", "attacker.example")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                       "clientInfo": {"name": "rebinding", "version": "1"}}
        }))
        .send()
        .await?;
    assert!(
        response.status().is_client_error(),
        "a foreign Host must be refused, got {}",
        response.status()
    );
    Ok(())
}
