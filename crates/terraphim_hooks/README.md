# terraphim_hooks

Rewrite text and check command strings against a vocabulary you supply when building hooks for coding assistants or Git.

## Overview

`terraphim_hooks` is a Rust library for hook authors. A thesaurus maps input phrases to canonical terms or actions. Your hook supplies that mapping, calls the library and decides what to do with the result.

## Installation

Add `terraphim_hooks` as a Cargo dependency. The example below targets the workspace crate at `crates/terraphim_hooks` and uses `terraphim_types` to construct a thesaurus. Use the `terraphim_types` dependency from the workspace’s `terraphim` registry, as declared in `crates/terraphim_hooks/Cargo.toml`, so that the term types match.

## Quick Start

Map an abbreviation to a canonical phrase and print the rewritten text.

```rust
use terraphim_hooks::{ReplacementService, Thesaurus};
use terraphim_types::{NormalizedTerm, NormalizedTermValue};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut thesaurus = Thesaurus::new("documentation".to_owned());
    thesaurus.insert(
        NormalizedTermValue::from("kb"),
        NormalizedTerm::new(1, NormalizedTermValue::from("knowledge base")),
    );

    let result = ReplacementService::new(thesaurus).replace("Read the kb")?;
    println!("{}", result.result);
    Ok(())
}
```

```text
Read the knowledge base
```

## Core Concepts

- **Replacement.** `ReplacementService` substitutes mapped terms. `HookResult` carries the original text, the result and a change indicator, so a hook can preserve its existing output when nothing changes.
- **Validation.** `ValidationService` interprets canonical values of `allow`, `warn` and `block` as decisions. Other values request a rewrite.
- **Binary discovery.** `discover_binary` looks for `terraphim-agent` on `PATH`, then at `./target/release/terraphim-agent` and `~/.cargo/bin/terraphim-agent`.

## Common Recipes

- **Find terms without rewriting.** Call `ReplacementService::find_matches`. It masks existing URLs during matching and maps match offsets back to the original text.
- **Preserve input after an error.** Use `replace_fail_open` to receive the original text with error information if replacement fails.
- **Apply a validation result.** Use `should_block` to decide whether to stop the hook's operation and `final_text` to retrieve the effective text.

## Configuration

The library takes the thesaurus from its caller. It does not discover a knowledge graph configuration file. Replacement defaults to plain text. Choose a link format with `ReplacementService::with_link_type`.

## Limitations and Known Issues

- The crate ships no hook executable and does not register hooks with Git or coding assistants.
- Validation uses the first matching rule. It allows unmatched input and fails open on a matching error. It does not parse shell syntax or enforce a sandbox.
- Binary discovery invokes the external `which` utility for the `PATH` lookup. Its fallback paths use a fixed executable name and do not read `CARGO_HOME`.

## Getting Help

Include the thesaurus entries, sample input and returned result when reporting a problem. [Terraphim Clients issues](https://git.terraphim.cloud/terraphim/terraphim-clients/issues)

## Licence

Apache-2.0
