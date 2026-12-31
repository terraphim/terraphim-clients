# Search stack specifications

The documents in this directory define the externally observable contracts of
three products. They are pinned independently: a later version of one product
does not silently change another document.

| Specification | Product and version | Contract boundary |
|---|---|---|
| [terraphim-grep 3.1.3](terraphim-grep-3.1.3.md) | terraphim-clients `terraphim-grep` | CLI behaviour, arguments, exits, files read, result order and content, configuration, question and model use, updates and JSON. The existing 3.1.3 document remains canonical for the released binary. |
| [terraphim-grep current-main supplement](terraphim-grep-current-main.md) | Post-release current main `a170e08d` | The additive, currently unreleased `--rule FILE` interface, its rule schema, Rust/Blood test scanning, allow-list and failure-closed semantics. |
| [fff-search 0.11.0](fff-search-0.11.0.md) | crates.io `fff-search` library | Public SDK, file finder and grep interfaces, query syntax, traversal, scoring and ordering, persistent state, git and watcher behaviour. Internal implementation details are identified separately where they are not stable API contracts. |
| [ripgrep 16.0.0](ripgrep-16.0.0.md) | BurntSushi `ripgrep` (`rg`) | CLI and pattern semantics, file selection, traversal and ignore rules, output and replacement, regex engines, sorting, configuration and diagnostics. It does not define unrelated tools, language internals, or performance. |

## Version pins

- terraphim-grep: released `3.1.3`, source identity and release provenance in
  the document. It depends on `fff-search =0.11.0` and `fff-query-parser
  =0.11.0`.
- fff-search: exact crates.io 0.11.0 package, checksum
  `a80ed5bdfa89cc81cb314374a4460da880d68e4c81d9574a587f28757a9c943e`.
- ripgrep: tag `16.0.0`, annotated tag object
  `68069f88a80c072663be2c3405aa0fc724d6a796`, peeled tree commit
  `669cb4c755db20b26c3af3d923c042ae224c7496`. The locally observed binary
  reports `ripgrep 16.0.0`, `features:+pcre2`, `simd(compile):+NEON`.

`ripgrep` here means the BurntSushi `rg` program. It is not the Rust `ignore`
crate or fff-search's optional `ripgrep` feature. The fff-search document
covers those integration points where they affect its own public behaviour.

## Normative convention

`MUST`, `MUST NOT`, `SHOULD`, `SHOULD NOT` and `MAY` follow RFC 2119.
Normative requirement identifiers are unique within each document:

- `GREP-3.1.3-<AREA>-NNN`
- `FFF-0.11.0-<AREA>-NNN`
- `RG-16.0.0-<AREA>-NNN`

Where a specification and its pinned source disagree, the pinned source wins
and the specification has a defect. A specification is not permission for
implementation-specific assumptions to become stable public API.

## Validation

Validate the complete set with:

```sh
python3 scripts/check_search_stack_specs.py
```

For terraphim-grep's source/test/probe traceability, also run its historical
checker and live probes:

```sh
python3 scripts/check_terraphim_grep_spec.py
python3 scripts/probe_terraphim_grep_spec.py --binary /path/to/terraphim-grep-3.1.3
```

The generic validator does not replace the product-specific tests referenced
by each document. It checks the expected product set (including the current-main
supplement), version IDs, document structure, unique per-area numbering,
traceability-ID references, Markdown fences and absence of unfinished-work
markers.

When the exact fff-search package is available, it also verifies that the
specification's 148 binary suffixes equal the packaged source list. An explicit
source path is optional and useful for conformance hosts:

```sh
python3 scripts/check_search_stack_specs.py \
  --fff-source /path/to/fff-search-0.11.0
```
