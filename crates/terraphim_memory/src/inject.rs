//! The text the memory hook injects into a prompt, and its size.
//!
//! Moved from `terraphim_agent::memory_bench` (terraphim-clients#571) so that
//! `memory apply` in the library and the retrieval benchmark in the CLI
//! measure one payload definition.

use serde::{Deserialize, Serialize};
use terraphim_agent_evolution::MemoryItem;

/// Number of memory items the hook injects per prompt. The retrieval
/// benchmark computes recall@5 and MRR over exactly this many hits.
pub const RETRIEVAL_LIMIT: usize = 5;

/// Size of what the memory hook would add to a prompt, in bytes and in an
/// estimated token count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectedSize {
    /// Bytes the hook would inject: the length of [`hook_output`] minus the
    /// length of the prompt itself. Zero when no items are injected.
    pub bytes: u64,
    /// Estimate only: `bytes` divided by four, rounded up. Four bytes per
    /// token is a rule of thumb for English text under common tokenisers;
    /// nothing here runs a tokeniser.
    pub estimated_tokens: u64,
}

/// Header line the memory hook writes above the injected items.
pub const INJECTED_HEADER: &str = "## Relevant memory";

/// Exact text the memory hook would submit for `prompt` with `items`
/// injected: the prompt unchanged, then (only when there are items) a blank
/// line, [`INJECTED_HEADER`], and one line per item carrying its id, type and
/// content. With no items the output is the prompt, byte for byte.
///
/// This is the single definition of the injection payload. `memory apply`
/// measures it; [`injected_size`] subtracts the prompt from it.
pub fn hook_output(prompt: &str, items: &[MemoryItem]) -> String {
    let mut out = String::from(prompt);
    if items.is_empty() {
        return out;
    }
    out.push_str("\n\n");
    out.push_str(INJECTED_HEADER);
    out.push('\n');
    for item in items {
        out.push_str(&format!(
            "- [{}] {:?}: {}\n",
            item.id, item.item_type, item.content
        ));
    }
    out
}

/// Tokens estimated for `bytes`: `bytes / 4` rounded up. An estimate, not a
/// tokeniser result; see [`InjectedSize::estimated_tokens`].
pub fn estimate_tokens(bytes: u64) -> u64 {
    bytes.div_ceil(4)
}

/// Bytes the memory hook would inject for `prompt` given the retrieved
/// `items`, plus the labelled four-bytes-per-token estimate.
///
/// The prompt's own bytes are not counted: `bytes` is the length of
/// [`hook_output`] minus the length of `prompt`, so an empty `items` gives
/// `bytes == 0` and `estimated_tokens == 0`.
pub fn injected_size(prompt: &str, items: &[MemoryItem]) -> InjectedSize {
    let output = hook_output(prompt, items);
    let bytes = (output.len() - prompt.len()) as u64;
    InjectedSize {
        bytes,
        estimated_tokens: estimate_tokens(bytes),
    }
}
