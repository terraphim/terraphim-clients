//! Terraphim agent memory and learnings as a library.
//!
//! This is the code behind `terraphim-agent memory`, `learn` and `suggest`,
//! moved out of the CLI (terraphim-clients#571) so a long-running agent can
//! call it in-process instead of spawning the binary. The CLI is a thin layer
//! over this crate, and both read and write one on-disk substrate:
//!
//! | Data | Location |
//! |---|---|
//! | Memory items | `<root>/terraphim/evolution/cli-agent.json`, `<root>` = `TERRAPHIM_DEFAULT_DATA_PATH` or the OS configuration directory |
//! | Learnings | `.terraphim/learnings/` in the working directory, else `<data dir>/terraphim/learnings/` |
//! | Shared learnings | Markdown under `TERRAPHIM_LEARNINGS_DIR`, else the local data directory's `learnings/`, with a `shared/` subdirectory |
//!
//! Entry points:
//!
//! * [`memory::Memory`]: capture, retrieve, apply and provenance; and
//!   [`memory::scope`] for the knowledge graphs memory is scoped to.
//! * [`record::RetrievedRecord`]: the JSON record `terraphim-agent memory
//!   retrieve --json` prints, with its closed [`record::Trust`] names and the
//!   [`record::RetrievalPath`] (`kg` or `fallback`) that served it.
//! * [`learnings::Learnings`]: capture, query and correct.
//! * [`learnings::suggest::approve`] and [`learnings::suggest::reject`]
//!   (feature `shared-learning`, on by default).
//!
//! Every retrieval or query result carries its source, its concepts and a
//! [`TrustLevel`]. No function in this crate starts a subprocess.
#![forbid(unsafe_code)]

pub mod inject;
pub mod learnings;
pub mod memory;
pub mod record;
pub mod retrieve;
#[cfg(feature = "shared-learning")]
pub mod shared_learning;
pub mod store;

pub use learnings::{LearningHit, Learnings};
pub use memory::{Capture, Memory, MemoryHit, Retrieval};
pub use record::{RetrievalPath, RetrievedRecord, Trust};
pub use terraphim_agent_evolution::ImportanceLevel;
pub use terraphim_types::shared_learning::TrustLevel;
