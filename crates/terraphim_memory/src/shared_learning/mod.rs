//! Shared learning store: learnings aggregated across agents, deduplicated
//! with BM25 and promoted by trust level (L1/L2/L3).
//!
//! Moved out of `terraphim_agent::shared_learning` (terraphim-clients#571)
//! with its Markdown format and directories unchanged. The Gitea wiki sync,
//! which shells out to `gitea-robot`, stays in the CLI so that this library
//! starts no subprocess.
//!
//! # Trust Levels
//!
//! - **L1 (Unverified)**: Auto-captured from various sources, advisory only
//! - **L2 (Peer-Validated)**: Applied 3+ times across 2+ agents with positive outcome
//! - **L3 (Human-Approved)**: CTO review via `/evolve` or Gitea issue approval

pub mod markdown_store;
mod redaction;
pub mod store;
pub mod types;
pub mod validation;

pub use markdown_store::{MarkdownLearningStore, MarkdownStoreConfig, MarkdownStoreError};
pub use redaction::redact_secrets;
pub use store::{SharedLearningStore, StoreConfig};
pub use terraphim_types::shared_learning::{LearningStore, SuggestionStatus};
pub use types::{
    LearningSource as SharedLearningSource, SharedLearning, TrustLevel, effective_trust,
    meets_l2_criteria, status_is_usable,
};
