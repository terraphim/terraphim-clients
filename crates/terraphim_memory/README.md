# terraphim_memory

Terraphim agent memory and learnings as a library. This is the code behind
`terraphim-agent memory`, `learn` and `suggest`, moved out of the CLI
(terraphim-clients#571) so that a long-running agent such as terraphim-bot can
call it in-process instead of spawning the binary.

`terraphim-agent` is a thin CLI over this crate. Both read and write one
on-disk substrate, so there is no second retriever and no version skew
between a library and an installed binary.

No function in this crate starts a subprocess. Procedure replay and the
Gitea wiki sync, which do, stay in `terraphim-agent`.

## Storage

The formats and locations are the ones the CLI has always used.

| Data | Location |
|---|---|
| Memory items | `<root>/terraphim/evolution/cli-agent.json`, where `<root>` is `TERRAPHIM_DEFAULT_DATA_PATH` or the OS configuration directory |
| Learnings | `.terraphim/learnings/` under the working directory when its parent exists, else `<data dir>/terraphim/learnings/`; `TERRAPHIM_DEFAULT_DATA_PATH` selects `<path>/terraphim/learnings/` |
| Shared learnings | Markdown under `TERRAPHIM_LEARNINGS_DIR`, else `<local data dir>/learnings/` (`directories` project `com.aks.terraphim`), with cross-agent entries in its `shared/` subdirectory |
| Suggestion metrics | `.terraphim/suggestion-metrics.jsonl` under the working directory |

## Memory

```rust,ignore
use terraphim_memory::{Capture, ImportanceLevel, Memory};
use terraphim_types::RoleName;

let memory = Memory::for_cli()?; // or Memory::open(&absolute_root)?
let saved = memory.capture(
    &Capture::new("bun install is the sanctioned way")
        .provenance("issue-571")
        .importance(ImportanceLevel::High),
)?;

let retrieval = memory.retrieve(&RoleName::new("Engineer"), thesaurus, "package manager", None, Some(5))?;
for hit in &retrieval.hits {
    println!("{} {:?} {:?} {}", hit.source.uri, hit.concepts, hit.trust, hit.item.content);
}

let application = memory.apply(&role, thesaurus, prompt)?; // rewrites, injected items, payload size
let provenance = memory.provenance(&saved.id)?;
let scope = terraphim_memory::memory::scope(&terraphim_memory::memory::default_kg_dir())?;
```

| Item | Purpose |
|---|---|
| `Memory::open`, `Memory::for_cli` | Select the data root |
| `Memory::capture(&Capture)` | Store an item; `Capture` sets content, provenance tag and importance |
| `Memory::retrieve` | Knowledge-graph retrieval, identical to `memory retrieve` for a role with a thesaurus |
| `Memory::retrieve_fallback` | Query-term retrieval for a role with no thesaurus, identical to `memory retrieve` for such a role |
| `Retrieval::records` | The `memory retrieve --json` records (`record::RetrievedRecord`) |
| `Memory::apply` | Thesaurus rewrites and injected items for a prompt, identical to `memory apply` |
| `Memory::provenance` | Source, type, importance, capture time and trust of one item |
| `memory::scope` | Role and project knowledge graphs under a KG directory |
| `Memory::items` | Every stored item, both retention buckets |

Every `MemoryHit` carries `source` (ID, `memory://` URI, provenance tag and
store path), `concepts` and `trust`. Retrieval is concept-based: a query that
names none of the role's concepts returns no hits, and an item must contain
two concepts to be indexed. `Retrieval::query_concepts` tells the two empty
cases apart.

`terraphim-agent memory retrieve <query> --json` prints `Retrieval::records()`
as a JSON array, best first, and `[]` when nothing matches. Each element has
exactly the fields `id` (stable item ID), `content`, `source`
(`memory://<id>`), `concept` (the concept the match went through, null on the
fallback), `trust` (`owner`, `verified`, `derived` or `untrusted`, mapped from
`TrustLevel` L3 to L0), `score` (higher is better) and `retrieval` (`kg` or
`fallback`). The fallback, `Memory::retrieve_fallback`, serves roles that
configure no thesaurus: an item's score is the number of distinct query terms
its content contains, ignoring case.

The thesaurus is an input. The CLI builds it from the selected role's
configuration; a library caller can build one from a KG directory with
`learnings::build_kg_thesaurus_with_hash`.

Importance (#274): `Capture::importance` sets the stored importance, and High
and Critical items are kept in long-term memory. The CLI still captures at
Medium; its `--importance` flag is tracked in #274.

Trust: memory items and local learnings have no validation path, so they are
always `TrustLevel::L1` (`memory::MEMORY_TRUST`, `learnings::LEARNING_TRUST`).
Promotion to L2 and L3 happens in the shared learning store.

## Learnings

```rust,ignore
use terraphim_memory::Learnings;

let learnings = Learnings::for_cli();
learnings.capture("git push --force origin main", "remote: rejected", 1)?;
for hit in learnings.query("git push", false)? {
    println!("{:?} {:?} {:?} {}", hit.source, hit.concepts, hit.trust, hit.entry.summary());
}
learnings.correct(&id, "git push --force-with-lease")?;
```

With the `shared-learning` feature (on by default):

```rust,ignore
use terraphim_memory::learnings::suggest::{approve, reject, SuggestionMetrics};
use terraphim_memory::shared_learning::{SharedLearningStore, StoreConfig};

let store = SharedLearningStore::open(StoreConfig::default()).await?;
let metrics = SuggestionMetrics::new(SuggestionMetrics::default_path());
let approved = approve(&store, &metrics, &id).await?; // now L3
let rejected = reject(&store, &metrics, &other_id, Some("wrong tool")).await?;
```

`TrustLevel` is re-exported from `terraphim_types::shared_learning`.

## Lower-level modules

`store` (the typed, locked evolution and learning store), `retrieve` (the
rolegraph retrieval), `inject` (the hook payload and its size),
`learnings::{capture, compile, export_kg, redaction}` and `shared_learning`
are public for the CLI and the MCP server. Prefer the types above.

## Features

| Feature | Default | Enables |
|---|---|---|
| `shared-learning` | yes | `shared_learning` store, `learnings::suggest` |

## Testing

```sh
cargo test -p terraphim_memory
cargo test -p terraphim_agent --test memory_library_round_trip
```

The second command runs the real `terraphim-agent` binary against the same
temporary directories as the library, in both directions.
