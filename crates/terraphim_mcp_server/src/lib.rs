//! MCP (Model Context Protocol) server for Terraphim AI.
//!
//! Exposes Terraphim search, autocomplete, knowledge-graph and file tools as
//! MCP tools so that AI development tools (Claude, Cursor, Zed and others)
//! can invoke them over the standard MCP wire protocol.
//!
//! The tools are the built-in `terraphim_tools` registry, served by
//! `terraphim_mcp` (terraphim-ai#3633), the only crate that speaks rmcp. This
//! crate adds the document resources and the explicit-store `agent_*` tools
//! through `terraphim_mcp`'s protocol-free hooks, and the binary's command
//! line.
//!
//! # Transports
//!
//! - **stdio**: for local development and editor integration.
//! - **streamable HTTP**: `--sse` (the flag keeps its name) serves the MCP
//!   endpoint at `/mcp`. rmcp 3 has no legacy SSE transport.
//!
//! # Key types
//!
//! - [`build_server`]: builds the MCP server ([`McpServer`]).
//! - [`resource_mapper::TerraphimResourceMapper`]: maps Terraphim documents to
//!   MCP resources.

// The workspace is a forbid-soundness project: no `unsafe` in the library or
// binary target of this crate (terraphim-clients#447, #310). The integration
// tests under `tests/` are separate crates and keep their own, listed
// exceptions - see the `no_new_unsafe_sites` guard.
#![forbid(unsafe_code)]

mod agent_tools;
mod catalogue;
pub mod resource_mapper;
mod resources;
mod server;

pub use server::{BuildError, build_server};
pub use terraphim_mcp::server::{HttpConfig, McpServer, ServeError};
