//! Terraphim Sessions - AI Coding Assistant History Management
//!
//! This crate provides session management for AI coding assistant history,
//! supporting multiple sources including Claude Code and Cursor IDE.
//!
//! ## Features
//!
//! - `terraphim-session-analyzer`: Enable TSA integration for enhanced Claude Code parsing
//! - `tsa-full`: TSA with Cursor connector support
//! - `enrichment`: Enable knowledge graph enrichment via terraphim
//! - `full`: All features enabled
//!
//! ## Example Usage
//!
//! ```rust,ignore
//! use terraphim_sessions::{SessionService, ConnectorRegistry};
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     let service = SessionService::new();
//!     let sessions = service.list_sessions().await?;
//!
//!     for session in sessions {
//!         println!("{}: {} messages", session.id, session.messages.len());
//!     }
//!     Ok(())
//! }
//! ```

// The workspace is a forbid-soundness project: no `unsafe` in the library or
// binary target of this crate (terraphim-clients#447, #310). The integration
// tests under `tests/` are separate crates and keep their own, listed
// exceptions - see the `no_new_unsafe_sites` guard.
#![forbid(unsafe_code)]

mod cache;
pub mod connector;
pub mod git_export;
pub mod model;
pub mod producer;
pub mod record;
pub mod record_log;
pub mod redaction;
pub mod service;

#[cfg(feature = "terraphim-session-analyzer")]
pub mod cla;

#[cfg(feature = "enrichment")]
pub mod enrichment;

#[cfg(feature = "search-index")]
pub mod search;

/// Test-support builders for the cass-parity suite. Compiled only for tests;
/// never part of the release surface.
#[cfg(test)]
pub mod search_tests_support;

// Re-exports for convenience
pub use cache::{SESSION_CACHE_SCHEMA_VERSION, SessionCacheOutcome, SessionCachePolicy};
pub use connector::{
    ConnectorRegistry, ConnectorStatus, ImportOptions, ImportRecord, SessionConnector,
};
pub use model::{
    ContentBlock, FileAccess, FileOperation, Message, MessageRole, Session, SessionMetadata,
};
#[cfg(feature = "enrichment")]
pub use service::SessionCluster;
pub use service::SessionService;

#[cfg(feature = "enrichment")]
pub use enrichment::{
    ConceptMatch, ConceptOccurrence, EnrichmentConfig, EnrichmentResult, SessionConcepts,
    SessionEnricher, find_related_sessions, search_by_concept,
};

#[cfg(feature = "search-index")]
pub use search::{search_sessions, session_to_document};

#[cfg(all(feature = "search-index", feature = "enrichment"))]
pub use search::search_sessions_hybrid;

/// Crate version
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
