# Changelog

All notable changes to terraphim_memory are documented here.

## [3.0.0] - Unreleased

### Changed
- **Breaking:** shared-learning markdown front matter is written and read with
  `terraphim_yaml` 3.0.0 instead of the deprecated `serde_yaml` 0.9, so
  `unsafe-libyaml` (RUSTSEC-2024-0449) leaves the dependency graph
  (terraphim-ai#3699). `terraphim_yaml` keeps the serde_yaml 0.9 behaviour
  that this front matter uses. It differs on some malformed or unusual YAML
  (duplicate keys, tab-only lines after block scalars, U+2028, the alias
  expansion limit), as listed in `KNOWN_DIVERGENCES` in terraphim-core
  `crates/terraphim_yaml/tests/differential.rs`. Its errors do not give the
  line and column that serde_yaml errors gave (terraphim-core#148).
  Learning files written by the serde_yaml build read back unchanged
  (`tests/learning_yaml_files.rs`). Public API:
  `MarkdownStoreError::Yaml` now wraps `terraphim_yaml::Error` instead of
  `serde_yaml::Error`.
