# Changelog

All notable changes to terraphim_grep are documented here.

## [3.1.5] - 2026-12-31

### Added
- `--rule FILE` checks a rule over a folder and fails when something breaks it
  (#718).

### Fixed
- Updates on Linux keep a program that starts (#717). The GNU build runs on
  systems with glibc 2.28 or later. A static MUSL program updates to the MUSL
  build. The new program must start before it replaces the old one. If it does
  not start, the installed program stays.

## [3.1.3] - 2026-12-27

### Fixed
- `update`, `check-update` and `help` can be searched for (#677). They are
  commands only when they stand alone. `terraphim-grep -- update` searches for
  the word on its own.
- A query that is a whole term of the vocabulary finds its aliases also when it has
  capital letters outside ASCII (#685).
- The same query over the same files returns the same chunks (#676). Equal
  relevance scores order by path, then line, except as stated for #685 below. Before, file modification times
  decided which matches a limited search returned.
- One file returns as many matches as `-n` allows (#676). Before, a file never
  returned more than 200, and nothing reported the cut.
- A search no longer reads the git status of the repository around the search
  folder (#678). In a home folder that is a repository, that made a search of 188
  small files take 25 seconds.
- `check-update` succeeds for a copy that a package manager installed (#709). It
  prints how to update. Before, it printed that text as a refused update and
  returned exit code 1. `update` still refuses, with exit code 1.

### Changed
- `terraphim-grep --json update` searches for "update" (#677). Before, it started
  the updater. Scripts use `--self-update` or `--check-update` instead.
- A query of three or more words that matches nothing as a phrase is read as a
  question (#679). It returns the passages of 40 lines that rank best for its
  words, up to about 8,000 tokens. Before, it returned nothing with exit code 1.
  `--exact` turns this off. It does not apply to a query that matches as a phrase.
- For a query that is a whole term of the vocabulary, a line with the complete
  canonical phrase ranks above a line with only an alias or a part of it (#685).
- For a query that is one identifier with letters and digits, equal scores order
  by the revision number that follows the identifier on the line, highest first
  (#685). This does not show which record is authoritative.
- `--answer` and `--force-rlm` send those passages to the model, up to about 32,000
  tokens, however few there are (#679).
- With `--haystack all`, code and documentation chunks are in one order by score,
  path and line. Before, all code chunks came first.
- `--files` orders by match score, then path. The boost for files with
  uncommitted changes or recent commits is gone, also from the reported `score`.
  A pattern such as `git:modified` still selects files by git status.
- A repository that another user owns now counts as a repository, so its hidden
  files are searched and `node_modules`, `target/debug` and similar folders are
  left out only by its ignore files. Before, that depended on `safe.directory`.

### Added
- JSON output has the keys `truncated`, `matches_found` and
  `matches_found_is_lower_bound`. Text output reports a cut with one line on
  stderr (#676).
- JSON output has the key `matched_by`: `"phrase"` or `"question"`. For a
  question, `matches_found` counts ranked passages instead of lines (#679).
- `--exact`: match the query only as one phrase (#679).
- `--self-update` and `--check-update` (#677).
- Library: `HybridResults::to_chunks_for` gives code and documentation chunks in one
  order for a query (#676, #685). `to_chunks` still lists all code chunks first.
- Library: `TerraphimGrep::search_with_truncation` and `SearchTruncation`.
- Library: `TerraphimGrep::search_phrase_or_question` with `SearchOutcome` and
  `MatchedBy`, and the module `question`. `TerraphimGrep::search` still matches
  phrases only (#679).

## [1.21.13 to 3.1.2]

### Fixed
- RLM synthesis is now opt-in (#81). A `NeedsSynthesis`/`NeedsExpansion` verdict no
  longer triggers a chat completion unless `--answer` or `--force-rlm` was passed, so
  an `OPENROUTER_API_KEY` present in the environment can no longer turn a millisecond
  grep into a ~20s LLM round trip (and time out the caller's tool budget).

### Added
- `--search-only` (alias `--no-rlm`): hard-disables LLM synthesis for a run and skips
  building the LLM client entirely. Mutually exclusive with `--answer`/`--force-rlm`.

## [1.21.12] - 2026-08-16

### Fixed
- Report the truthful `chunks_returned` in the `Insufficient` sufficiency path
  (#3190, #94) instead of the total chunks examined.

### Changed
- Canonical-main consolidation after the divergent v1.21.11 release branch (#97);
  workspace version moves to 1.21.12.

## [1.20.0] - 2026-05-25

### Added
- Initial release: hybrid grep with KG boosting and RLM fallback
- fff-search 0.8.2 integration for code-search feature
- Debian packaging, Homebrew formula, multi-platform binaries
