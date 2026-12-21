//! The stable JSON record of one retrieved memory item.
//!
//! `terraphim-agent memory retrieve <query> --json` prints a JSON array of
//! [`RetrievedRecord`]s, best first, and nothing else. An empty result is `[]`.
//! Each element has exactly these fields:
//!
//! | Field | Type | Meaning |
//! |---|---|---|
//! | `id` | string | Stable item ID, unchanged for the item's lifetime |
//! | `content` | string | The stored lesson text |
//! | `source` | string | `memory://<id>`, the URI the item is indexed under |
//! | `concept` | string or null | Knowledge-graph concept the match went through; null on the fallback path |
//! | `trust` | `"owner"`, `"verified"`, `"derived"` or `"untrusted"` | See [`Trust`] |
//! | `score` | unsigned integer | Higher is better; comparable only within one result |
//! | `retrieval` | `"kg"` or `"fallback"` | See [`RetrievalPath`] |
//!
//! On the `kg` path `score` is the rolegraph rank (node, edge and document
//! rank summed); on the `fallback` path it is the number of distinct query
//! terms the content contains.

use serde::{Deserialize, Serialize};
use terraphim_types::shared_learning::TrustLevel;

use crate::memory::{MemoryHit, Retrieval};

/// Which retrieval served a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RetrievalPath {
    /// The role's thesaurus, through terraphim_automata and a scratch
    /// rolegraph: [`crate::retrieve::retrieve`].
    Kg,
    /// The role configures no thesaurus, so the text retrieval
    /// [`crate::retrieve::retrieve_lexical`] served the result.
    Fallback,
}

/// Trust of a retrieved item, as a closed set of names.
///
/// Mapped one to one from [`TrustLevel`]:
///
/// | Trust | Level | Meaning |
/// |---|---|---|
/// | `owner` | L3 | Approved by a human |
/// | `verified` | L2 | Peer-validated across agents |
/// | `derived` | L1 | Captured, not validated; every memory item today |
/// | `untrusted` | L0 | Extracted from agent output, not reviewed |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    /// L3: human-approved.
    Owner,
    /// L2: peer-validated.
    Verified,
    /// L1: captured but unvalidated.
    Derived,
    /// L0: extracted and unreviewed.
    Untrusted,
}

impl From<TrustLevel> for Trust {
    fn from(level: TrustLevel) -> Self {
        match level {
            TrustLevel::L3 => Trust::Owner,
            TrustLevel::L2 => Trust::Verified,
            TrustLevel::L1 => Trust::Derived,
            TrustLevel::L0 => Trust::Untrusted,
        }
    }
}

/// One element of the `memory retrieve --json` array; see the module docs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievedRecord {
    /// Stable item ID.
    pub id: String,
    /// Stored lesson text.
    pub content: String,
    /// `memory://<id>`.
    pub source: String,
    /// Concept the knowledge-graph match went through; `None` on the fallback.
    pub concept: Option<String>,
    /// Trust of the item.
    pub trust: Trust,
    /// Rank; higher is better.
    pub score: u64,
    /// Which retrieval served this item.
    pub retrieval: RetrievalPath,
}

impl RetrievedRecord {
    /// The record of `hit`, served by `retrieval`.
    pub fn new(hit: &MemoryHit, retrieval: RetrievalPath) -> Self {
        Self {
            id: hit.item.id.clone(),
            content: hit.item.content.clone(),
            source: hit.source.uri.clone(),
            concept: hit.concepts.first().cloned(),
            trust: hit.trust.into(),
            score: hit.rank,
            retrieval,
        }
    }
}

impl Retrieval {
    /// The hits as records, in rank order.
    pub fn records(&self) -> Vec<RetrievedRecord> {
        self.hits
            .iter()
            .map(|hit| RetrievedRecord::new(hit, self.path))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_names_form_a_closed_set() {
        let names: Vec<String> = [
            TrustLevel::L3,
            TrustLevel::L2,
            TrustLevel::L1,
            TrustLevel::L0,
        ]
        .into_iter()
        .map(|level| serde_json::to_string(&Trust::from(level)).unwrap())
        .collect();
        assert_eq!(
            names,
            ["\"owner\"", "\"verified\"", "\"derived\"", "\"untrusted\""]
        );
        assert!(serde_json::from_str::<Trust>("\"L1\"").is_err());
    }

    #[test]
    fn retrieval_path_serialises_as_kg_or_fallback() {
        assert_eq!(serde_json::to_string(&RetrievalPath::Kg).unwrap(), "\"kg\"");
        assert_eq!(
            serde_json::to_string(&RetrievalPath::Fallback).unwrap(),
            "\"fallback\""
        );
    }

    #[test]
    fn record_rejects_unknown_fields() {
        let json = r#"{"id":"a","content":"c","source":"memory://a","concept":null,
            "trust":"derived","score":1,"retrieval":"fallback","extra":0}"#;
        assert!(serde_json::from_str::<RetrievedRecord>(json).is_err());
    }
}
