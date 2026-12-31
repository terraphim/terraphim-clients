# Changelog

All notable changes to terraphim_agent are documented here.

## [3.1.5] - 2026-12-31

Version 3.1.4 was published only as programs on GitHub. It holds the fix for
`sessions search` below and nothing else that is new.

### Added
- `librarian news` proposes, checks and applies vocabulary changes from public
  news (#724). It is available on Unix.
- `librarian audit` checks a stored revision against the current sources and
  writes nothing to the store. `--since` compares it with another revision (#701).
- The command guard can block the 1Password CLI, except `op inject` with an
  output that stays in memory (#727, #749). This is off by default.
  `TERRAPHIM_GUARD_OP_INJECT_ONLY=1` turns it on. `guard --skill PATH` finds such
  commands in skill files.
- `validate --connectivity --domain-model FILE` checks whether the matching
  concepts of a text are connected in a domain model (#703).

### Fixed
- Updates on Linux keep a program that starts (#717). The GNU build runs on
  systems with glibc 2.28 or later. A static MUSL program updates to the MUSL
  build. The new program must start before it replaces the old one. If it does
  not start, the installed program stays.
- `sessions search` no longer crashes when the first message of a
  session has a multibyte character at byte 100 (#730).
- A search in a role finds a concept by its display heading too (#696).

## [3.1.3] - 2026-12-27

### Added
- `librarian`: changes a layer of terms, norms and rules through proposals, a
  machine gate and recorded human decisions (#665).
- `sessions` imports from MiniMax, Devin, Grok, Nimbalyst, Kilo and Antigravity
  (#670).
- `sessions` keeps the imported sessions in a cache file and imports again when a
  source file changes (#668). `--refresh` imports again, `--no-cache` ignores the
  file, and `TERRAPHIM_SESSIONS_CACHE_DIR` sets its folder.

### Fixed
- `search` in offline mode looks for a complete role term in the spelling of the
  query and in its canonical form, and ranks before it applies the limit (#686).
  For one identifier with letters and digits, results without a graph score order
  by the revision number that follows it.
- `replace` replaces an input that is one complete role term, whatever its case
  (#686).
- `sessions search` finds literal text again, and one Claude session no longer
  appears twice when two connectors read it (#667).
- An import limit keeps the newest sessions of all sources together, not the
  first ones in connector order (#670).
- More forms of keys that start with `sk-` are redacted from sessions (#668).

## [3.0.0] - Unreleased

### Changed
- **Breaking:** YAML front matter (commands, shared learnings) is read with
  `terraphim_yaml` 3.0.0 instead of the deprecated `serde_yaml` 0.9, so
  `unsafe-libyaml` (RUSTSEC-2024-0449) leaves the dependency graph
  (terraphim-ai#3699). `terraphim_yaml` keeps the serde_yaml 0.9 behaviour
  that this front matter uses. It differs on some malformed or unusual YAML
  (duplicate keys, tab-only lines after block scalars, U+2028, the alias
  expansion limit), as listed in `KNOWN_DIVERGENCES` in terraphim-core
  `crates/terraphim_yaml/tests/differential.rs`. Its errors do not give the
  line and column that serde_yaml errors gave (terraphim-core#148).
  Public API: `CommandRegistryError::YamlError` now wraps
  `terraphim_yaml::Error` instead of `serde_yaml::Error`.

## [1.21.12] - 2026-08-16

### Fixed
- Packaged dependency graph repair (#95, #96): the published package resolves
  `terraphim_sessions >= 1.21.2` from the canonical terraphim sparse index;
  guarded by the `packaged_install_graph_regression` end-to-end test.
- Release-workflow hardening: strict semver/`release_tag`/`target_repo` input
  validation, version propagation asserted across shipped binaries (#67, #95).

### Added
- Cursor IDE session import via `terraphim_sessions` `CursorConnector` (#2515).

### Changed
- Canonical-main consolidation after the divergent v1.21.11 release branch (#97);
  explicit package version moves 1.21.2 -> 1.21.12 in lockstep with the workspace.

## Unreleased

### Added
- `LearningStore::query_relevant` now uses Terraphim role-graph hybrid
  scoring: `RoleGraph::query_graph` ranks candidates by graph rank when a
  role graph is configured, and a `min_trust` filter plus
  `applicable_agents` gate are preserved. Substring text matching remains
  as the no-graph fallback. (Refs #850)

### Changed
- `check-update` / `update` now use the **R2 manifest backend** by default
  (`downloads.terraphim.ai`), with GitHub Releases as an automatic fallback.
  This removes the `403 rate limit exceeded` failure on shared IPs and requires
  no `GITHUB_TOKEN` for the common case.
- Self-update installs to the running executable's directory (no longer
  shadowed by a stale `~/.cargo/bin` copy).
- `update` can now replace the currently-running binary (atomic rename).

### Environment variables (new)
- `TERRAPHIM_UPDATE_BACKEND` — `r2` (default) | `github` (force the fallback).
- `TERRAPHIM_UPDATE_BASE_URL` — override the manifest base URL (e.g. a staging
  bucket).
- `GITHUB_TOKEN` — forwarded to the GitHub fallback backend to avoid
  rate limiting.

## [1.20.4] - 2026-06-13

### Fixed
- Hermetic integration tests now bootstrap `Terraphim Engineer` via `role_config` in
  test settings instead of a missing `terraphim_server/` path from the polyrepo split.

### Added
- Crate-specific `README.md` with install instructions, feature flags, and quick start.