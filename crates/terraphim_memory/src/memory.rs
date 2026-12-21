//! Typed memory API: capture, retrieve, apply, provenance and scope.
//!
//! [`Memory`] reads and writes the evolution file the `terraphim-agent memory`
//! commands use (`<root>/terraphim/evolution/cli-agent.json`), through the
//! same [`AgentStore`] and the same knowledge-graph [`retrieve`]. A memory
//! captured here is returned by `terraphim-agent memory retrieve`, and the
//! reverse. Nothing here starts a process.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use terraphim_agent_evolution::{ImportanceLevel, MemoryItem, MemoryItemType};
use terraphim_types::shared_learning::TrustLevel;
use terraphim_types::{RoleName, Thesaurus};

use crate::inject::{InjectedSize, RETRIEVAL_LIMIT, hook_output, injected_size};
use crate::record::RetrievalPath;
use crate::retrieve::{RetrievedMemory, collect_memory_items, retrieve, retrieve_lexical};
use crate::store::AgentStore;

/// Tag prefix the store writes for a capture's provenance tag.
pub const PROVENANCE_TAG_PREFIX: &str = "provenance:";

/// Trust level of every memory item.
///
/// A memory item has no validation path: nothing records that it was applied
/// or approved, so it is unverified (L1). Peer validation and approval belong
/// to the shared learning store, whose entries carry their own effective
/// trust.
pub const MEMORY_TRUST: TrustLevel = TrustLevel::L1;

/// What to capture.
#[derive(Debug, Clone)]
pub struct Capture<'a> {
    /// Authored lesson text; must not be blank, at most 1 MB.
    pub content: &'a str,
    /// Optional provenance tag, stored as `provenance:<tag>`.
    pub provenance_tag: Option<&'a str>,
    /// Importance. High and Critical items are kept in long-term memory.
    pub importance: ImportanceLevel,
}

impl<'a> Capture<'a> {
    /// A capture at Medium importance with no provenance tag, which is what
    /// `terraphim-agent memory capture` writes.
    pub fn new(content: &'a str) -> Self {
        Self {
            content,
            provenance_tag: None,
            importance: ImportanceLevel::Medium,
        }
    }

    /// Set the provenance tag.
    pub fn provenance(mut self, tag: &'a str) -> Self {
        self.provenance_tag = Some(tag);
        self
    }

    /// Set the importance.
    pub fn importance(mut self, importance: ImportanceLevel) -> Self {
        self.importance = importance;
        self
    }
}

/// Where a memory item came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySource {
    /// Stored item ID.
    pub id: String,
    /// `memory://<id>`, the URL the item is indexed under for retrieval.
    pub uri: String,
    /// Provenance tag given at capture, if any.
    pub provenance_tag: Option<String>,
    /// Evolution file the item is stored in.
    pub store_path: PathBuf,
}

/// One retrieved memory item with its source, concepts and trust.
#[derive(Debug, Clone)]
pub struct MemoryHit {
    /// The stored item.
    pub item: MemoryItem,
    /// Graph rank: the sum of node rank, edge rank and document rank.
    pub rank: u64,
    /// Where the item came from.
    pub source: MemorySource,
    /// Concept(s) the rolegraph recorded for this match; see
    /// [`crate::retrieve::RetrievedMemory::matched_concepts`].
    pub concepts: Vec<String>,
    /// Always [`MEMORY_TRUST`].
    pub trust: TrustLevel,
}

/// The result of [`Memory::retrieve`].
#[derive(Debug, Clone)]
pub struct Retrieval {
    /// Concepts from the role's thesaurus that the query itself named. Empty
    /// means the query is outside the role's knowledge graph.
    pub query_concepts: Vec<String>,
    /// Matching items, best-ranked first.
    pub hits: Vec<MemoryHit>,
    /// Number of memory items in the store, across both retention buckets.
    pub store_size: usize,
    /// Which retrieval produced `hits`.
    pub path: RetrievalPath,
}

/// A thesaurus term the hook would rewrite in a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConceptMatch {
    /// Text matched in the prompt.
    pub term: String,
    /// Concept the term normalises to.
    pub concept: String,
    /// Byte span of the match in the prompt, when known.
    pub span: Option<(usize, usize)>,
}

/// The result of [`Memory::apply`]: what the hook would do to a prompt.
#[derive(Debug, Clone)]
pub struct Application {
    /// Terms the hook would rewrite.
    pub matches: Vec<ConceptMatch>,
    /// Memory items the hook would inject, at most [`RETRIEVAL_LIMIT`].
    pub hits: Vec<MemoryHit>,
    /// The exact text the hook would submit.
    pub output: String,
    /// Size of the injected text.
    pub injected: InjectedSize,
}

/// Provenance of one stored memory item.
#[derive(Debug, Clone)]
pub struct Provenance {
    /// Where the item came from.
    pub source: MemorySource,
    /// Item type.
    pub item_type: MemoryItemType,
    /// Importance at capture.
    pub importance: ImportanceLevel,
    /// Capture time.
    pub created_at: DateTime<Utc>,
    /// Always [`MEMORY_TRUST`].
    pub trust: TrustLevel,
}

/// Memory operations over one agent data root.
#[derive(Debug, Clone)]
pub struct Memory {
    store: AgentStore,
}

impl Memory {
    /// Open an absolute data root; see [`AgentStore::open`].
    ///
    /// # Errors
    /// Rejects relative, traversing, symlinked or inaccessible roots.
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            store: AgentStore::open(root)?,
        })
    }

    /// Open the root the CLI uses: `TERRAPHIM_DEFAULT_DATA_PATH`, else the OS
    /// configuration directory; see [`AgentStore::for_cli`].
    ///
    /// # Errors
    /// Returns an error for a missing default location or invalid root.
    pub fn for_cli() -> Result<Self> {
        Ok(Self {
            store: AgentStore::for_cli()?,
        })
    }

    /// The underlying store.
    pub fn store(&self) -> &AgentStore {
        &self.store
    }

    /// Capture a memory item and return it as stored.
    ///
    /// # Errors
    /// Rejects blank or oversized content and tags, and busy, corrupt or
    /// unwritable stores.
    pub fn capture(&self, capture: &Capture<'_>) -> Result<MemoryItem> {
        self.store.memory_capture_with_importance(
            capture.content,
            capture.provenance_tag,
            capture.importance.clone(),
        )
    }

    /// Every stored memory item, across both retention buckets.
    ///
    /// # Errors
    /// Returns filesystem and JSON errors for an unreadable or corrupt store.
    pub fn items(&self) -> Result<Vec<MemoryItem>> {
        Ok(collect_memory_items(
            &self.store.load_evolution()?.memory.current_state,
        ))
    }

    /// Retrieve memory items for `query`, ranked by the role's knowledge
    /// graph exactly as `terraphim-agent memory retrieve` ranks them.
    ///
    /// # Errors
    /// Returns store errors and thesaurus or rolegraph failures.
    pub fn retrieve(
        &self,
        role: &RoleName,
        thesaurus: Thesaurus,
        query: &str,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<Retrieval> {
        let items = self.items()?;
        let outcome = retrieve(role, thesaurus, &items, query, offset, limit)?;
        Ok(Retrieval {
            query_concepts: outcome.query_concepts,
            hits: self.hits(outcome.hits),
            store_size: items.len(),
            path: RetrievalPath::Kg,
        })
    }

    /// Retrieve memory items for `query` when the role configures no
    /// thesaurus, with the text retrieval [`retrieve_lexical`]. The result's
    /// `query_concepts` is empty and its `path` is
    /// [`RetrievalPath::Fallback`].
    ///
    /// # Errors
    /// Returns filesystem and JSON errors for an unreadable or corrupt store.
    pub fn retrieve_fallback(
        &self,
        query: &str,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<Retrieval> {
        let items = self.items()?;
        let hits = retrieve_lexical(&items, query, offset, limit);
        Ok(Retrieval {
            query_concepts: Vec::new(),
            hits: self.hits(hits),
            store_size: items.len(),
            path: RetrievalPath::Fallback,
        })
    }

    fn hits(&self, retrieved: Vec<RetrievedMemory>) -> Vec<MemoryHit> {
        retrieved
            .into_iter()
            .map(|hit| MemoryHit {
                source: self.source_of(&hit.item),
                rank: hit.rank,
                concepts: hit.matched_concepts,
                item: hit.item,
                trust: MEMORY_TRUST,
            })
            .collect()
    }

    /// Preview what the memory hook does to `prompt`: the thesaurus terms it
    /// rewrites and the memory items it injects, as `terraphim-agent memory
    /// apply` reports them.
    ///
    /// # Errors
    /// Returns store errors and thesaurus or rolegraph failures.
    pub fn apply(
        &self,
        role: &RoleName,
        thesaurus: Thesaurus,
        prompt: &str,
    ) -> Result<Application> {
        let matches = terraphim_hooks::ReplacementService::new(thesaurus.clone())
            .find_matches(prompt)?
            .into_iter()
            .map(|m| ConceptMatch {
                term: m.term,
                concept: m.normalized_term.value.to_string(),
                span: m.pos,
            })
            .collect();
        let hits = self
            .retrieve(role, thesaurus, prompt, None, Some(RETRIEVAL_LIMIT))?
            .hits;
        let items: Vec<MemoryItem> = hits.iter().map(|hit| hit.item.clone()).collect();
        Ok(Application {
            matches,
            output: hook_output(prompt, &items),
            injected: injected_size(prompt, &items),
            hits,
        })
    }

    /// Provenance of the item with exactly this ID.
    ///
    /// # Errors
    /// Returns an error for an invalid or unknown ID, or an unreadable store.
    pub fn provenance(&self, id: &str) -> Result<Provenance> {
        let item = self.store.memory_show(id)?;
        Ok(Provenance {
            source: self.source_of(&item),
            item_type: item.item_type,
            importance: item.importance,
            created_at: item.created_at,
            trust: MEMORY_TRUST,
        })
    }

    fn source_of(&self, item: &MemoryItem) -> MemorySource {
        MemorySource {
            id: item.id.clone(),
            uri: format!("memory://{}", item.id),
            provenance_tag: item
                .tags
                .iter()
                .find_map(|tag| tag.strip_prefix(PROVENANCE_TAG_PREFIX))
                .map(str::to_owned),
            store_path: self.store.memory_path(),
        }
    }
}

/// One entry of a knowledge-graph directory, in directory order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KgEntry {
    /// A role knowledge graph: any subdirectory other than `projects`.
    Role(PathBuf),
    /// The `projects` subdirectory itself.
    ProjectsDir(PathBuf),
    /// An entry inside `projects`, listed straight after [`KgEntry::ProjectsDir`].
    Project(PathBuf),
}

/// The knowledge graphs memory is scoped to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    /// Directory that was read.
    pub kg_dir: PathBuf,
    /// Whether it exists; when false, `entries` is empty.
    pub exists: bool,
    /// Its entries in directory order.
    pub entries: Vec<KgEntry>,
}

impl Scope {
    /// Number of subdirectories of `kg_dir`: role graphs plus `projects`.
    pub fn subdirectory_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| !matches!(entry, KgEntry::Project(_)))
            .count()
    }
}

/// The CLI's knowledge-graph directory: `<config dir>/terraphim/kg`.
pub fn default_kg_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("terraphim")
        .join("kg")
}

/// Read the role and project knowledge graphs under `kg_dir`.
///
/// # Errors
/// Returns an error when an existing directory cannot be read.
pub fn scope(kg_dir: &Path) -> Result<Scope> {
    let mut entries = Vec::new();
    let exists = kg_dir.exists();
    if exists {
        for entry in std::fs::read_dir(kg_dir)
            .with_context(|| format!("Cannot read {}", kg_dir.display()))?
        {
            let path = entry?.path();
            if !path.is_dir() {
                continue;
            }
            if path.file_name().is_some_and(|name| name == "projects") {
                let projects = std::fs::read_dir(&path)
                    .with_context(|| format!("Cannot read {}", path.display()))?;
                entries.push(KgEntry::ProjectsDir(path));
                for project in projects {
                    entries.push(KgEntry::Project(project?.path()));
                }
            } else {
                entries.push(KgEntry::Role(path));
            }
        }
    }
    Ok(Scope {
        kg_dir: kg_dir.to_owned(),
        exists,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use terraphim_types::{NormalizedTerm, NormalizedTermValue};

    fn thesaurus() -> Thesaurus {
        let mut t = Thesaurus::new("kg".to_string());
        for (synonym, concept, id) in [
            ("bun", "bun", 1),
            ("package manager", "bun", 1),
            ("install", "install", 2),
        ] {
            t.insert(
                NormalizedTermValue::from(synonym),
                NormalizedTerm::new(id, NormalizedTermValue::from(concept)),
            );
        }
        t
    }

    fn memory() -> (tempfile::TempDir, Memory) {
        let root = tempfile::tempdir().unwrap();
        let memory = Memory::open(root.path()).unwrap();
        (root, memory)
    }

    #[test]
    fn retrieved_hit_carries_source_concept_and_trust() {
        let (_root, memory) = memory();
        let saved = memory
            .capture(&Capture::new("bun install is the sanctioned way").provenance("issue-571"))
            .unwrap();

        let retrieval = memory
            .retrieve(
                &RoleName::new("role"),
                thesaurus(),
                "package manager",
                None,
                None,
            )
            .unwrap();

        assert_eq!(retrieval.store_size, 1);
        assert_eq!(retrieval.path, RetrievalPath::Kg);
        assert_eq!(retrieval.query_concepts, vec!["bun".to_string()]);
        let hit = &retrieval.hits[0];
        assert_eq!(hit.item.id, saved.id);
        assert_eq!(hit.source.uri, format!("memory://{}", saved.id));
        assert_eq!(hit.source.provenance_tag.as_deref(), Some("issue-571"));
        assert_eq!(hit.source.store_path, memory.store().memory_path());
        assert!(!hit.concepts.is_empty());
        assert_eq!(hit.trust, TrustLevel::L1);
    }

    #[test]
    fn fallback_retrieval_needs_no_thesaurus() {
        let (_root, memory) = memory();
        let saved = memory
            .capture(&Capture::new("bun install is the sanctioned way"))
            .unwrap();
        memory.capture(&Capture::new("unrelated note")).unwrap();

        let retrieval = memory.retrieve_fallback("BUN", None, None).unwrap();

        assert_eq!(retrieval.path, RetrievalPath::Fallback);
        assert_eq!(retrieval.store_size, 2);
        assert!(retrieval.query_concepts.is_empty());
        assert_eq!(retrieval.hits.len(), 1);
        assert_eq!(retrieval.hits[0].item.id, saved.id);
        assert_eq!(retrieval.hits[0].rank, 1);
        assert!(retrieval.hits[0].concepts.is_empty());
        let records = retrieval.records();
        assert_eq!(records[0].source, format!("memory://{}", saved.id));
        assert_eq!(records[0].concept, None);
        assert_eq!(records[0].trust, crate::record::Trust::Derived);
        assert_eq!(records[0].retrieval, RetrievalPath::Fallback);
    }

    #[test]
    fn capture_keeps_the_requested_importance() {
        let (_root, memory) = memory();
        let critical = memory
            .capture(&Capture::new("never force-push main").importance(ImportanceLevel::Critical))
            .unwrap();
        let medium = memory.capture(&Capture::new("prefer bun")).unwrap();

        let state = memory
            .store()
            .load_evolution()
            .unwrap()
            .memory
            .current_state;
        assert_eq!(critical.importance, ImportanceLevel::Critical);
        assert!(state.long_term.contains_key(&critical.id));
        assert_eq!(medium.importance, ImportanceLevel::Medium);
        assert!(state.short_term.iter().any(|item| item.id == medium.id));
        assert_eq!(memory.items().unwrap().len(), 2);
    }

    #[test]
    fn apply_reports_rewrites_and_the_injected_payload() {
        let (_root, memory) = memory();
        let saved = memory
            .capture(&Capture::new("bun install is the sanctioned way"))
            .unwrap();
        let prompt = "which package manager should I install with";

        let application = memory
            .apply(&RoleName::new("role"), thesaurus(), prompt)
            .unwrap();

        let concepts: Vec<&str> = application
            .matches
            .iter()
            .map(|m| m.concept.as_str())
            .collect();
        assert_eq!(concepts, vec!["bun", "install"]);
        assert_eq!(application.hits[0].item.id, saved.id);
        assert!(application.output.starts_with(prompt));
        assert!(application.output.contains(&saved.id));
        assert_eq!(
            application.injected.bytes,
            (application.output.len() - prompt.len()) as u64
        );
    }

    #[test]
    fn provenance_names_the_stored_item() {
        let (_root, memory) = memory();
        let saved = memory
            .capture(&Capture::new("lesson").provenance("session-9"))
            .unwrap();

        let provenance = memory.provenance(&saved.id).unwrap();

        assert_eq!(provenance.source.id, saved.id);
        assert_eq!(
            provenance.source.provenance_tag.as_deref(),
            Some("session-9")
        );
        assert_eq!(provenance.importance, ImportanceLevel::Medium);
        assert_eq!(provenance.created_at, saved.created_at);
        assert_eq!(provenance.trust, TrustLevel::L1);
        assert!(memory.provenance("unknown-id").is_err());
    }

    #[test]
    fn scope_lists_role_and_project_graphs() {
        let root = tempfile::tempdir().unwrap();
        let kg = root.path().join("kg");
        std::fs::create_dir_all(kg.join("engineer")).unwrap();
        std::fs::create_dir_all(kg.join("projects").join("bot")).unwrap();
        std::fs::write(kg.join("notes.md"), "not a graph").unwrap();

        let scope = scope(&kg).unwrap();

        assert!(scope.exists);
        assert_eq!(scope.subdirectory_count(), 2);
        assert!(scope.entries.contains(&KgEntry::Role(kg.join("engineer"))));
        let projects = scope
            .entries
            .iter()
            .position(|e| *e == KgEntry::ProjectsDir(kg.join("projects")))
            .unwrap();
        assert_eq!(
            scope.entries[projects + 1],
            KgEntry::Project(kg.join("projects").join("bot"))
        );

        let missing = super::scope(&root.path().join("absent")).unwrap();
        assert!(!missing.exists);
        assert!(missing.entries.is_empty());
    }
}
