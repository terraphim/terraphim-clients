# terraphim_mcp_server

Connect a Model Context Protocol (MCP) client to Terraphim so it can search documents and work with related terms.

## Overview

`terraphim_mcp_server` exposes document search, file discovery, term matching and document resources to MCP clients. Run it as a subprocess over standard input and output, or start a local HTTP server using MCP streamable HTTP.

The tools are the built-in `terraphim_tools` registry served by `terraphim_mcp`; this crate adds the document resources, the opt-in agent tools and the command line.

## Installation

From the root of the `terraphim-clients` checkout, build the server with Cargo.

```bash
cargo build --locked -p terraphim_mcp_server
```

The executable is named `terraphim_mcp_server`.

## Quick Start

To let an MCP client launch the server over stdio, use this command from the workspace root. The built-in server profile provides a default role without a local knowledge graph.

```bash
cargo run --locked -p terraphim_mcp_server -- --profile server
```

The process waits for MCP JSON-RPC messages on stdin. On initialisation, the response identifies the server as `terraphim-mcp` and advertises the `tools` and `resources` capabilities. Startup logs go to stderr in stdio mode.

## Core Concepts

- **Profile.** The default `desktop` profile provides the Terraphim Engineer role with a local knowledge graph. The `server` profile starts with a default role without a graph.
- **Project configuration.** The server discovers `.terraphim/` from the working directory unless you pass `--config-dir`. Loaded project roles are merged into the base profile.
- **Knowledge graph.** A role can provide a vocabulary of related terms for term matching and file-path ranking. File-path ranking uses that vocabulary when the selected role has a local graph and its thesaurus loads successfully.

## Common Recipes

### Check the local HTTP server

Run the server in one terminal.

```bash
cargo run --locked -p terraphim_mcp_server -- --profile server --sse
```

In another terminal, check readiness.

```bash
curl -fsS http://127.0.0.1:8000/health
```

The response reports uptime in seconds.

```json
{"status":"ok","transport":"streamable-http","uptime_secs":0}
```

The MCP endpoint is `/mcp` (streamable HTTP). The flag keeps its old name, `--sse`, but the legacy SSE endpoints `/sse` and `/message` no longer exist: rmcp 3 removed that transport, so clients must use streamable HTTP. On a loopback bind address the server refuses requests whose `Host` header is not a loopback name, which guards against DNS rebinding.

### Inspect the available options

```bash
cargo run --locked -p terraphim_mcp_server -- --help
```

## Configuration

| Option | Behaviour |
| --- | --- |
| `--profile` | Selects `desktop` or `server` as the base configuration. |
| `--config-dir` | Sets the starting directory for discovering `.terraphim/`. |
| `--sse` | Serves MCP streamable HTTP at `/mcp` instead of stdio (the legacy SSE transport is gone). |
| `--bind` | Sets the HTTP listener address. Defaults to `127.0.0.1:8000`. |
| `--agent-data-dir` | Enables agent memory and learning tools with an absolute local directory in stdio mode. |

## Limitations and Known Issues

- The HTTP listener has no built-in authentication or TLS. The default bind address is loopback.
- Agent memory and learning tools are disabled by default. The CLI rejects `--agent-data-dir` together with `--sse`.
- The server builds the selected role's autocomplete index at startup, in both transports.
- If discovery finds no project configuration, the server uses its selected profile. If it finds malformed configuration via an explicit `--config-dir`, startup fails.

## Library API (2.0.0)

Version 2.0.0 is a breaking release of the library. The binary's flags are unchanged (see above for what `--sse` now serves).

- `build_server(config, version, agent_store)` returns the `McpServer` (re-exported from `terraphim_mcp`); serve it with `serve_stdio` or mount `http_router(&HttpConfig, shutdown)`.
- In-process consumers can build a server with `build_server` and run tools with `McpServer::call`.
- `resource_mapper` returns `terraphim_mcp` resource types (`ResourceInfo`, `ResourceText`) instead of rmcp types.

## Getting Help

Include the startup options, selected role, transport and relevant logs in a report. [Terraphim Clients issues](https://git.terraphim.cloud/terraphim/terraphim-clients/issues)

## Licence

Apache-2.0
