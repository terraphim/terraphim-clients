//! Shared Learning System for Terraphim AI
//!
//! The store, its Markdown format and the trust rules live in the
//! `terraphim_memory` library (terraphim-clients#571) and are re-exported
//! here unchanged. This module keeps the CLI-only parts: the Gitea wiki sync,
//! which runs `gitea-robot` as a subprocess, and cross-agent injection.
//!
//! # Architecture
//!
//! ```text
//! Learning Capture → BM25 Deduplication → Trust Promotion → Gitea Wiki Sync
//!        ↓                    ↓                  ↓                  ↓
//!  Multiple Sources    Merge Duplicates   L1→L2→L3          Wiki Pages
//! ```

mod wiki_sync;

pub use terraphim_memory::shared_learning::*;
pub use wiki_sync::{
    GiteaWikiClient, GiteaWikiConfig, WikiSyncError, WikiSyncReport, WikiSyncService,
};

#[cfg(feature = "cross-agent-injection")]
pub mod injector;
#[cfg(feature = "cross-agent-injection")]
pub use injector::{InjectionError, InjectionResult, InjectorConfig, LearningInjector};
