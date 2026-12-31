# terraphim-grep 3.1.3: formal specification

| Item | Value |
|------|-------|
| Product | `terraphim-grep` command-line program (crate `terraphim_grep`) |
| Version | 3.1.3 |
| Source commit | `a90c983` (terraphim-clients `main`) |
| Released 3.1.3 source | Gitea `f0ae97a0` (source commit of GitHub tag `v3.1.3` at `536bcabe`, tree `9d893698`; Gitea has no `v3.1.3` tag); `git diff --quiet f0ae97a0 a90c983 -- crates/terraphim_grep Cargo.toml Cargo.lock` exits 0 on 2026-12-28 |
| Previous release compared | 3.1.2, `cc3d628` |
| Third-party behaviour pinned by `Cargo.lock` | `fff-search` 0.11.0, `fff-query-parser` 0.11.0, `terraphim_config` / `terraphim_automata` / `terraphim_types` 3.1.2 |
| Tracking | Gitea #714 |

Where this document and the source at `a90c983` disagree, the source is right and
this document has a defect. Where the README and this document disagree, this
document records what the program does; see [Open questions](#14-open-questions-and-known-defects).

## 1. Scope

This specification covers what a user or a script can observe from the
`terraphim-grep` binary built with default features (`llm`, `code-search`):
arguments, exit codes, standard output and standard error, which files are read,
which results come back and in which order, and what is written to disk.

### 1.1 Non-goals

This specification does not define:

- The Rust library API, except where a library function is the source of a CLI behaviour.
- The wording or quality of model output, or any model provider's protocol beyond section 11.
- Timing, memory use or parallelism, except the determinism rules.
- Human-readable log lines and their wording.
- The internal fuzzy score of `--files` mode, which belongs to `fff-search` 0.11.0.
- The update backend (manifest format, signatures, download), which belongs to `terraphim_update`.
- Behaviour on Windows and macOS. Probes were run on Linux only.
- Builds with `--no-default-features`.

The program has **no regular-expression mode and no fuzzy content search**.
Content search is literal text only (section 5).

### 1.2 Normative keywords

**MUST**, **MUST NOT**, **SHOULD**, **SHOULD NOT** and **MAY** have their RFC 2119
meanings and apply to a conforming implementation of this CLI. Requirements are
the bullet items that start with a bold identifier
`GREP-3.1.3-<AREA>-<nnn>`. Other text is explanatory.

Some requirements describe behaviour that is probably unintended. They are
written as observed so that a change is noticed, and they are cross-referenced
to section 14.

### 1.3 Glossary

| Term | Meaning |
|------|---------|
| Search root | One value of `--paths`; a directory or a regular file. Default `.`. |
| Content mode | The default mode: search file contents. |
| Files mode | `--files`: search file names. |
| Folder mode | `--folder`: offline passage search over notes. |
| Haystack | `code`, `docs` or `all`: which file kinds are searched. |
| Chunk | One result: text, source path, line range, score, haystack label. |
| Thesaurus / vocabulary | Map from a normalised alias to a concept (`nterm`, optional `url`). |
| Role | A named configuration that selects a vocabulary and, optionally, a model. |
| Concept | A vocabulary entry matched by the query. |
| Canonical phrase | The `nterm` of the vocabulary entry whose key is the whole query. |
| Record identifier | A query that is one token of letters and digits, with at least one of each. |
| Passage / window | A run of up to 40 consecutive lines, used to answer a question. |
| Phrase search | The literal search for the query text (and its aliases). |

## 2. Command-line interface

### 2.1 Synopsis

```text
terraphim-grep [OPTIONS] [QUERY]
terraphim-grep --self-update | --check-update
terraphim-grep update | check-update | help        (only as the sole argument)
```

### 2.2 Options

| Option | Value | Default | Notes |
|--------|-------|---------|-------|
| `-C`, `--context` | non-negative integer | `0` | Lines of context (content mode). |
| `-n`, `--max-results` | non-negative integer | `50` | Result limit. |
| `-H`, `--haystack` | `all`, `code`, `docs` | `all` | |
| `--paths` | one or more paths | `.` | |
| `--files` | flag | off | Files mode. |
| `--exact` | flag | off | Never read the query as a question. |
| `--role` | name | none | |
| `--thesaurus` | path | none | |
| `--kg-path` | directory | none | Write learned concepts. |
| `--role-config` | JSON file | none | Model settings. |
| `--answer` | flag | off | Ask the model for a structured answer. |
| `--force-rlm` | flag | off | Send results to the model. |
| `--search-only`, `--no-rlm` | flag | off | Never build a model client. |
| `--folder` | directory | none | Folder mode. |
| `--source` | relative file | none | Needs `--folder`. |
| `--json` | flag | off | |
| `--self-update`, `--check-update` | flag | off | Exclusive. |
| `-h`, `--help`, `-V`, `--version` | flag | | `--version` prints `terraphim-grep 3.1.3`. |

### 2.3 Requirements

- **GREP-3.1.3-CLI-001** The program MUST accept exactly the options of section 2.2 with those names, aliases and defaults. An unknown option or an invalid value (for example `-H bad` or `-n abc`) MUST be a usage error.
- **GREP-3.1.3-CLI-002** The program MUST accept at most one positional `QUERY`. A search without a query MUST fail with exit code 2 and `Error: missing search query; ...` on standard error. An empty string is a query.
- **GREP-3.1.3-CLI-003** `--paths` MUST take every following non-option argument, so in `--paths dir word` the `word` is a second search root and not the query.
- **GREP-3.1.3-CLI-004** If the argument list is exactly one argument and that argument is `update`, `check-update` or `help`, the program MUST act as `--self-update`, `--check-update` or `--help` respectively.
- **GREP-3.1.3-CLI-005** Beside any other argument, and after `--`, the words `update`, `check-update` and `help` MUST be ordinary queries. As option values (for example `--role update`) they MUST stay values.
- **GREP-3.1.3-CLI-006** `--self-update` and `--check-update` MUST each be exclusive of every other argument, including a query and each other.
- **GREP-3.1.3-CLI-007** `--search-only` (alias `--no-rlm`) MUST conflict with `--answer` and with `--force-rlm`.
- **GREP-3.1.3-CLI-008** `--folder` MUST conflict with `--paths`, `--files`, `--role`, `--thesaurus`, `--role-config`, `--kg-path`, `--context`, `--haystack`, `--force-rlm` and `--answer`. `--source` MUST require `--folder`.
- **GREP-3.1.3-CLI-009** `--help` MUST state that `update`, `check-update` and `help` are commands only when given alone and MUST describe `--exact`.
- **GREP-3.1.3-CLI-010** Mode selection MUST be, in this order: update action; missing-query check; folder mode (`--folder`); files mode (`--files`); content mode.

## 3. Exit codes and output streams

| Situation | Exit |
|-----------|------|
| Content mode: at least one chunk, or an answer | 0 |
| Content mode: no chunk and no answer | 1 |
| Files mode: at least one match / none | 0 / 1 |
| Folder mode: completed, with or without matches | 0 |
| `--help`, `--version` | 0 |
| Usage error (clap), I/O error, configuration error, model request error | 2 |
| Update refused or reported failed | 1 |

- **GREP-3.1.3-EXIT-001** In content mode the program MUST exit 0 when the result has at least one chunk or a non-null answer, and 1 otherwise. A haystack that excludes every match MUST give 1.
- **GREP-3.1.3-EXIT-002** In files mode the program MUST exit 1 when there is no match.
- **GREP-3.1.3-EXIT-003** In folder mode a completed search with no match MUST exit 0.
- **GREP-3.1.3-EXIT-004** Usage errors and runtime errors MUST exit 2. A runtime error MUST be reported on standard error as `Error: <context chain>`, with or without `--json`, and no result document MUST be written to standard output.
- **GREP-3.1.3-EXIT-005** Results (human or JSON) MUST go to standard output. Log records, notices (cut, question, folder omission) and errors MUST go to standard error.
- **GREP-3.1.3-EXIT-006** The log filter MUST come from `RUST_LOG`; when it is unset the filter is `info,terraphim_grep=debug`, so log records appear on standard error by default.

## 4. Configuration and vocabulary

### 4.1 Role name

```text
if --thesaurus given:          role = --role or "default"       (project config is not read)
else if a .terraphim/ directory is found and its config loads:
        if --role is non-empty:                      role = --role
        else if selected_role names a loaded role:   role = selected_role
        else if default_role names a loaded role:    role = default_role
        else if exactly one role is loaded:          role = that key
        else if several roles are loaded:            error "multiple project roles found"
        else:                                        role = --role or "default"
else:                          role = --role or "default"
```

The `.terraphim/` directory is searched from the current working directory (not
from the search roots) upwards to the filesystem root; the first one wins. Its
configuration is `config.json` plus every `role-<name>.json`.

### 4.2 Vocabulary resolution order

1. `--thesaurus <path>`. A load failure is an error (exit 2).
2. `.terraphim/thesaurus-<candidate>.json`, where the candidates are, in order: the role name; the shortname of the project role with that key; and the key and shortname of every project role whose `name` equals the role name.
3. The first file named `*_thesaurus.json` found in `.`, `../docs/src`, `../../docs/src` (relative to the working directory). When the role is known the file name, split on non-alphanumeric characters and lowercased, must contain the role's tokens as a contiguous run.
4. The role of the user configuration (4.3).
5. An empty vocabulary.

A file found in step 2 or 3 that fails to load is an error (exit 2); there is no fall-through.

### 4.3 User configuration

The file is `$TERRAPHIM_CONFIG` if it names an existing file, otherwise
`${XDG_CONFIG_HOME:-$HOME/.config}/terraphim/embedded_config.json`.
The role is matched by exact `name`, then case-insensitively by `shortname` or
`name`. Its vocabulary is `kg.automata_path` (local file, loadable and non-empty),
otherwise the Markdown knowledge graph at `kg.knowledge_graph_local.path`.
A configuration that cannot be loaded, or an unknown role, is ignored silently.
The configuration's `default_role` and `selected_role` are **not** used.

### 4.4 Markdown knowledge graph

```text
files = every *.md under the directory, recursive, symlinks skipped, sorted by path
id = 1
for file in files (unreadable files skipped):
    concept = lower(trim(file stem))
    add key concept            -> {id, nterm: concept, display_value: stem}
    for each line "K::V" where lower(trim(K)) == "synonyms":
        for s in split(V, ","), trimmed, non-empty:
            add key lower(trim(s)) -> {id, nterm: concept, display_value: stem}
    id += 1
empty result => no vocabulary
```

### 4.5 Requirements

- **GREP-3.1.3-CFG-001** The role name MUST be resolved as in section 4.1. With `--thesaurus` the project roles MUST NOT be read, so a project with several roles is not an error.
- **GREP-3.1.3-CFG-002** A project with several roles and no `--role`, `selected_role`, `default_role` or `--thesaurus` MUST fail with exit code 2 and list the roles in sorted order. This applies to content mode only; files mode and folder mode MUST NOT read any role or vocabulary.
- **GREP-3.1.3-CFG-003** The vocabulary MUST be resolved in the order of section 4.2, and an explicit or discovered vocabulary file that cannot be loaded MUST be an error.
- **GREP-3.1.3-CFG-004** A `*_thesaurus.json` file that does not match a known role MUST NOT be used. A role is unknown only when `--role` is absent and the resolved name is `default`; then any such file MAY be used and the choice MUST be logged.
- **GREP-3.1.3-CFG-005** The user configuration MUST be located and the role matched as in section 4.3. A role's thesaurus MUST NOT be replaced by another role's thesaurus.
- **GREP-3.1.3-CFG-006** When no vocabulary is found, including for an unknown `--role`, the search MUST continue without one and MUST NOT fail.
- **GREP-3.1.3-CFG-007** A Markdown knowledge graph MUST be compiled as in section 4.4: the file stem is the concept, `synonyms::` lines add aliases, nested folders are included, and non-Markdown files are ignored.
- **GREP-3.1.3-CFG-008** A thesaurus JSON file MUST be accepted in the form `{"name": ..., "data": {key: {"id", "nterm", "url"?}}}`; keys are trimmed and lowercased on load and, when two become equal, the later entry wins.
- **GREP-3.1.3-CFG-009** Vocabulary keys and concept names MUST be normalised by trimming and Unicode lower-casing. No Unicode normalisation form (NFC/NFD) is applied.
- **GREP-3.1.3-CFG-010** Vocabulary keys shorter than two bytes MUST NOT match inside a query through the concept matcher.

## 5. Query language

A query is interpreted differently depending on whether it is an **exact
vocabulary term**: after trimming and lower-casing, the whole query is a
vocabulary key.

### 5.1 Plain queries (not an exact term)

The query is split on white space. Tokens that are file constraints are removed;
the remaining tokens are joined with **one** space and searched as one literal
string, line by line.

| Token form | Meaning | Note |
|------------|---------|------|
| `*.ext` (no further wildcard) | extension | ORed with other extensions |
| `dir/`, `/dir` | path segment | ANDed; literal text when it is the only token |
| pattern with a wildcard and `/`, or `{a,b}` with a letter | glob on the relative path | other wildcard tokens are literal text |
| `!<constraint>` | negation | |
| `!word` (word at least 3 bytes, with a letter or digit) | exclude paths containing `word` | `!rs`, `!=` stay literal |
| `type:x` | consumed, filters nothing | see OQ-2 |
| `\token` | literal `token` when it starts with `*`, `/` or `!` after the backslash | |
| `git:x`, `name:12`, `file.rs` | literal text | not constraints in content mode |

### 5.2 Exact-term queries

The whole query and every alias of its concept are searched as literal strings;
no constraint syntax is applied.

### 5.3 Case rules

"Smart case": a set of patterns is matched ignoring ASCII case when no pattern
in it contains an upper-case character, and exactly otherwise. Non-ASCII letters
are never case-folded by the content matcher.

For an exact term the patterns form two groups, each with its own smart-case
decision: a folded group (the query if it has no capital; each alias with ASCII
letters lowered when that leaves no capital; otherwise the Unicode lower-case of
the alias) and a verbatim group (the query if it has a capital; each alias that
still has a capital). A verbatim pattern whose ASCII-folded form is already in
the folded group is dropped.

### 5.4 Requirements

- **GREP-3.1.3-QRY-001** Content search MUST treat the query text literally. Regular-expression metacharacters MUST NOT have special meaning.
- **GREP-3.1.3-QRY-002** Content search MUST apply smart case as in section 5.3.
- **GREP-3.1.3-QRY-003** For a plain query, several words MUST be matched as one phrase with single spaces, after removal of constraint tokens.
- **GREP-3.1.3-QRY-004** For a plain query the constraint tokens of section 5.1 MUST be applied as listed; path, glob, text and negated constraints MUST all hold.
- **GREP-3.1.3-QRY-005** Extension constraints MUST be ORed with each other **and with the haystack's extension list**. Consequently `-H code "x *.md"` also searches Markdown and `-H docs "x *.rs"` also searches Rust (OQ-1).
- **GREP-3.1.3-QRY-006** A `type:` token MUST be removed from the text and MUST NOT restrict files; `!type:x` excludes every file (OQ-2).
- **GREP-3.1.3-QRY-007** A plain query made only of constraint tokens MUST give no results in a directory root, except that a lone path-segment token is literal text.
- **GREP-3.1.3-QRY-008** An exact-term query MUST search the literal query and every alias of the same `nterm`, independently of `-n` and of the displayed concept list. A line matched by several patterns MUST count once.
- **GREP-3.1.3-QRY-009** An exact-term query MUST NOT interpret constraint syntax, including inside an alias. Version 3.1.3 breaks this rule in a directory root when the typed query itself holds a filter, such as `*.rs` (OQ-15).
- **GREP-3.1.3-QRY-010** Alias expansion MUST NOT apply to a compound query that is not itself a vocabulary key; its constraints MUST still apply.
- **GREP-3.1.3-QRY-011** A vocabulary MUST only widen recall: every line that the plain search finds for the trimmed literal query MUST also be found for the exact term.
- **GREP-3.1.3-QRY-012** For a single-file root, constraints of a plain query MUST select or reject that file (extensions ORed among themselves, the rest ANDed); the haystack filter is applied to the file first.

## 6. File discovery

### 6.1 Content mode, directory root

Files are walked with these rules, then sorted by relative path (byte order,
`/` separators):

| Rule | Ancestor is a valid git repository | Otherwise |
|------|-----------------------------------|-----------|
| Hidden files and folders | searched | skipped |
| Built-in ignored folders (below) | searched | skipped |
| `.ignore` | honoured | honoured |
| `.gitignore`, git excludes | honoured | honoured only if some ancestor has a `.git` or `.jj` entry, valid or not |
| Anything under `.git/` | never | never |
| Symbolic links | not followed, not searched | same |

Built-in ignored folders (Linux): `node_modules`, `__pycache__`, `venv`,
`.venv`, `target/debug`, `target/release`, `target/rust-analyzer`,
`target/criterion`, `go/pkg/mod`, `.cargo/registry`, `.rustup/toolchains`,
`.gradle/caches`, `.m2/repository`, `.npm/_cacache`, `.pub-cache`, `.local/state`.

A valid repository is found as libgit2 finds it: walking upwards, the first
`.git` directory (or `.git` file with a `gitdir:` line, or the folder itself)
that has `HEAD`, `objects` and `refs` and is not bare decides. No git status is
read.

### 6.2 Which files are read

A listed file is searched only if all of these hold: not a known binary
extension; size from 1 to 262143 bytes; not a lockfile; in the haystack.
A file with NUL bytes and a text extension is searched.

Lockfiles: any name ending in `.lock` (case-insensitive), and `Cargo.lock`,
`package-lock.json`, `npm-shrinkwrap.json`, `yarn.lock`, `pnpm-lock.yaml`,
`bun.lockb`, `poetry.lock`, `Pipfile.lock`, `Gemfile.lock`, `composer.lock`,
`flake.lock`, `go.sum`.

| Haystack | Extensions (case-insensitive) |
|----------|-------------------------------|
| `code` | rs py pyi js jsx mjs cjs ts tsx go java kt kts c h cc cpp cxx hpp hh cs rb php swift m mm scala sh bash zsh fish ps1 sql lua pl pm r ex exs erl hrl hs ml mli clj cljs vue svelte zig nim dart groovy tf |
| `docs` | md markdown mdx rst adoc asciidoc txt org |
| `all` | every file |

The label of a chunk is `code` or `docs` under `-H code` / `-H docs`; under
`all` it is `docs` for a documentation extension and `code` for everything else.

### 6.3 Requirements

- **GREP-3.1.3-DSC-001** Each root MUST be a directory or a regular file. A missing path, a symbolic link or a special file given as a root MUST be an error (exit 2).
- **GREP-3.1.3-DSC-002** A directory root MUST be walked with the rules of section 6.1. Symbolic links MUST NOT be followed.
- **GREP-3.1.3-DSC-003** Hidden files and the built-in ignored folders MUST be included if and only if the root is in a valid git repository with a working tree (`.jj` or an empty `.git` does not count).
- **GREP-3.1.3-DSC-004** `.ignore` MUST always be honoured. `.gitignore` MUST be honoured only when an ancestor of the file has a `.git` or `.jj` entry.
- **GREP-3.1.3-DSC-005** A search MUST NOT read the git status of the surrounding repository.
- **GREP-3.1.3-DSC-006** Only files satisfying section 6.2 MUST be searched; lockfiles MUST be excluded from every haystack, also when named as a root.
- **GREP-3.1.3-DSC-007** Text files of 262144 bytes or more in the haystack MUST NOT be read and MUST be listed in `skipped_files` as root-relative paths, sorted within each root and concatenated in root order. Binary files MUST NOT be listed.
- **GREP-3.1.3-DSC-008** Haystack membership and chunk labels MUST follow section 6.2.
- **GREP-3.1.3-DSC-009** An explicitly named regular file MUST be searched without searching or checking its siblings, even if it is git-ignored or hidden; its `source` MUST be the file name alone.
- **GREP-3.1.3-DSC-010** Several roots MUST be searched in the order given. Overlapping roots MUST NOT be deduplicated in the phrase search: the same line MAY be returned and counted twice, with different `source` values (OQ-4).
- **GREP-3.1.3-DSC-011** `source` MUST be the path relative to its root, not including the root.

## 7. Search, ranking and limits

### 7.1 Candidates

For each root, matching lines are visited in (file path, line) order. Each
matching line becomes a candidate chunk with base score 1.0. With `-C N` the
chunk covers up to N lines before and after, clamped to the file; consecutive
matches that give the identical range form one candidate that stands for several
lines. Each line of chunk text is at most 512 bytes, cut on a character boundary.

The candidate limit per root is `-n`, unless the query matched a concept, is an
exact term or is a record identifier; then it is `max(5000, -n)`.

Matching lines are counted up to `max(candidate limit + 1, 1000)` per file.
Files are searched in steps of 512; 1, 2, 4, 8 and then 16 steps run at once.
When more lines have been found than can be kept, the search stops and the count
is a lower bound. The constants make the count the same on every host.

### 7.2 Concepts

Concepts are the vocabulary terms found in the lower-cased query (Aho-Corasick,
ASCII case-insensitive), plus every other key with the same `nterm`, sorted by
name. Each has score 1.0 and `id` 0. Up to `max(32, -n)` are used for ranking;
the first `-n` of them are reported.

### 7.3 Knowledge-graph boost

Let `N` be the number of ranking concepts and `B = N + 1.5`.

```text
boost = min( sum over concepts found in source path or content of (score / max score), N )
      + 0.5  if a documentation file has a concept on a line starting "#" or "synonyms::"
      + B    if the query is an exact term and the content contains the canonical phrase
      + B    (2B for an exact term) if the file stem equals the nterm or url stem of a concept
score = 1.0 + boost
```

"Found" means a case-insensitive occurrence with no alphanumeric character
immediately before or after it.

### 7.4 Total order

Candidates of all roots are pooled and ordered by:

1. `relevance_score`, highest first;
2. for a record identifier only, and only between equal scores: the revision, highest first (items without a revision last);
3. `source`, byte order;
4. `line_start`, then `line_end`;
5. the order of the roots on the command line. Two roots can give the same label, so `--paths a b` and `--paths b a` can differ.

Then the list is cut to `-n`. There is no pagination and no offset: `-n` is the only
way to see more results. A **revision** is found on one line: the
identifier (case-insensitive), not preceded by a letter, digit, `_` or `-`,
followed by a comma or white space; then `revision`, `rev`, `rev.` or `version`;
then a decimal number (trailing punctuation other than `-` and `_` removed).
The highest number on any line wins; for equal numbers one whose preceding
segment (bounded by `|.?!;`) contains the word `amendment` ranks first.

### 7.5 Requirements

- **GREP-3.1.3-RANK-001** Each phrase candidate MUST start with score 1.0; `relevance_score` in the output MUST include the boost of section 7.3.
- **GREP-3.1.3-RANK-002** Results MUST be in the total order of section 7.4, independent of modification times, git state, directory enumeration order and thread scheduling.
- **GREP-3.1.3-RANK-003** Under `-H all`, code and documentation chunks MUST share one order; all code chunks MUST NOT be placed first.
- **GREP-3.1.3-RANK-004** `-n` MUST be a single limit over all roots and haystacks, applied after ranking.
- **GREP-3.1.3-RANK-005** A file MUST be able to contribute as many matches as `-n` allows.
- **GREP-3.1.3-RANK-006** With `-C N`, chunks MUST cover the matched line plus up to N lines on each side, and identical ranges MUST occupy one place under the limit while counting every matching line. In a plain query, the two typed characters `\n` match a line break only if the root is a single file; the chunk MUST then end at the last line of the match. In a directory root they match a backslash and an `n` (OQ-14). A real line break in the query is white space, as in QRY-003.
- **GREP-3.1.3-RANK-007** The concept's own file MUST rank above files that only mention the concept, even when `-n` is small.
- **GREP-3.1.3-RANK-008** A concept MUST NOT boost a chunk in which it occurs only inside a longer word.
- **GREP-3.1.3-RANK-009** The boost MUST be computed as in section 7.3. For an exact term, a line with the complete canonical phrase MUST therefore rank above a line with only an alias or part of it, unless the other line is in the concept's own file (RANK-007). For any other query the formula gives no such preference.
- **GREP-3.1.3-RANK-010** For a record identifier, equal scores MUST order by revision as in section 7.4. The order MUST NOT be read as a statement of which record is authoritative.
- **GREP-3.1.3-RANK-011** Changing the role (and so the vocabulary) MUST be able to change which chunks are returned, their scores and their order; see the proof in section 13.3.
- **GREP-3.1.3-RANK-012** Without a vocabulary every phrase chunk MUST have score 1.0 and no concepts MUST be reported.

### 7.6 Completeness invariants

- **GREP-3.1.3-RANK-013** `truncated` MUST be true exactly when the returned chunks stand for fewer lines than `matches_found`.
- **GREP-3.1.3-RANK-014** `matches_found_is_lower_bound` MUST be true only when the program knows that further matching lines can exist that it did not count; otherwise `matches_found` MUST be exact.
- **GREP-3.1.3-RANK-015** `-n 0` MUST return no chunks, report the matching lines found, and exit 1. `truncated` follows RANK-013: true if a line matched, false if none did.

## 8. Questions

A query that matches nothing as a phrase can be read as a question.

### 8.1 Conditions

All of these: `--exact` is absent; `matches_found` is 0; at least 3 words remain
after removing file filters (parsed word by word with the content grammar; a glob
that ends in `?` is a word); at least 2 words give different non-empty term sets;
at least one window holds a term.

### 8.2 Terms and windows

```text
terms: lower-case the question; split on characters that are not alphanumeric, "_", "." or "-";
       strip trailing "."; a word is kept if it has >= 3 characters and is not a stop word;
       each word gives itself and then its parts at "_", ".", "-";
       strip the one suffix of ing/ed/es/s that leaves the shortest stem of >= 4 characters;
       keep first occurrences.
term stop words: a an and are at be by can did do does find for from get how in is it its me of on
       or show tell that the this to was what when where which who why with you your
BM25 tokens: split on non-alphanumeric except "_"; tokens of >= 2 bytes not in
       a an and are as at be by for from how in is it of on or that the this to was what when where which who why with
windows: consecutive blocks of 40 lines per file; the last may be shorter.
```

Ranking:

- *Rare order*: a term is held by a window if it is a substring of one of its lines (lower-cased). Weight `ln(1 + W / Wt)`, with `W` windows and `Wt` holding the term. A window holding any term scores the sum of its weights plus 0.25 times the weights of all terms held anywhere in its file.
- *BM25 order*: windows with a positive score, best first. The query tokens are the distinct BM25 tokens of the lower-cased question (not the stemmed terms). For a window, `tf` counts the tokens of its lower-cased text that equal a query token, `len` is the number of all its BM25 tokens, `avg` is the mean `len` over all `W` windows of all searched files, `df` is the number of windows with `tf > 0`, `k1 = 1.5` and `b = 0.75`. The score is the sum over query tokens with `tf > 0` of `idf * tf * (k1 + 1) / (tf + k1 * (1 - b + b * len / avg))`, where `idf = ln(1 + (W - df + 0.5) / (df + 0.5))`.
- *Joined order*: sum over both orders of `1 / (60 + position)`, position from 0. Ties go to the earlier window in (source, line) order.

Windows are then taken from the best down while they fit the budget, where a
window costs `ceil(bytes / 4) + 12` tokens; a window that does not fit is
skipped. At most `-n` are taken. The budget is 8000, or 32000 with `--answer` or
`--force-rlm`. The chosen windows are returned in (source, line) order.

### 8.3 Requirements

- **GREP-3.1.3-QST-001** The program MUST read a query as a question if and only if the conditions of section 8.1 hold.
- **GREP-3.1.3-QST-002** `--exact` MUST turn question handling off, and `matched_by` MUST then always be `phrase`.
- **GREP-3.1.3-QST-003** The searched files MUST be those of the phrase search (same haystack, discovery, size and lockfile rules), further restricted by the query's file filters; `?` after a path MUST NOT become a filter.
- **GREP-3.1.3-QST-004** Terms MUST be extracted as in section 8.2.
- **GREP-3.1.3-QST-005** Windows MUST be ranked by the joined order of section 8.2, independently of the order in which files are supplied.
- **GREP-3.1.3-QST-006** The returned passages MUST respect the token budget and `-n` and MUST be listed in (source, line) order with `relevance_score` 1.0; `-C` MUST NOT affect them.
- **GREP-3.1.3-QST-007** For a question, `matched_by` MUST be `question`, `matches_found` the number of ranked windows, `truncated` true if fewer were returned, and `matches_found_is_lower_bound` false.
- **GREP-3.1.3-QST-008** If windows were ranked but none can be returned (over budget, or `-n 0`), the output MUST have no chunks, `matched_by` `question`, and the model MUST NOT be sent the passages.
- **GREP-3.1.3-QST-009** A file under two roots MUST contribute its windows once.
- **GREP-3.1.3-QST-010** A passage MUST contain the current text of its lines; a window whose content no longer matches what was ranked MUST be left out.
- **GREP-3.1.3-QST-011** Files mode and folder mode MUST NOT rank passages.

## 9. Files mode

- **GREP-3.1.3-FIL-001** Files mode MUST match file names with the `fff-search` 0.11.0 fuzzy matcher and its file-search query grammar, without reading file content, roles, vocabularies or model settings. `-H` and `-C` have no effect.
- **GREP-3.1.3-FIL-002** Each root is canonicalised (a symbolic link to a folder is therefore followed) and listed with the rules of section 6.1. Binary files, lockfiles and large files MUST be listed. A regular file as a root is not matched by name: 3.1.3 returns either nothing or, for some short queries, the file path with a trailing `/` and score 0 (OQ-5).
- **GREP-3.1.3-FIL-003** Results MUST be ordered by score descending, then path, and MUST NOT be affected by git status or commit recency, either in order or in the reported score.
- **GREP-3.1.3-FIL-004** Paths MUST be absolute; duplicates from overlapping roots MUST be removed; `-n` MUST limit the pooled list.
- **GREP-3.1.3-FIL-005** A query with a `git:` constraint MUST select by git status; only such a query may read the status.

## 10. Folder mode

- **GREP-3.1.3-FLD-001** The query MUST be trimmed, non-empty, at most 512 UTF-16 code units and free of control characters, and `-n` MUST be positive; otherwise exit 2.
- **GREP-3.1.3-FLD-002** Only files with extension `md`, `markdown`, `mdown` or `txt` (any case) MUST be searched. There is no size limit and no built-in ignored folder list.
- **GREP-3.1.3-FLD-003** Hidden entries, symbolic links, `.ignore` and `.gitignore` entries (with or without a repository) MUST be skipped. Global git ignores and ignore files above the folder MUST NOT be read.
- **GREP-3.1.3-FLD-004** Matching MUST be literal substring after Unicode lower-casing of query and line. No vocabulary, role, constraint syntax or alias expansion applies.
- **GREP-3.1.3-FLD-005** Results MUST be in path order then line order, at most `-n`; `partial` MUST be true exactly when one more eligible match exists.
- **GREP-3.1.3-FLD-006** Lines touched by an HTML comment MUST NOT be matched or returned, except a task line with the marker `<!-- terraphim:block-id:ID -->` directly after a checkbox, which MUST be returned without the marker.
- **GREP-3.1.3-FLD-007** `--source` MUST be a relative path of normal components only and MUST name an eligible file; otherwise exit 2. Results are limited to it.
- **GREP-3.1.3-FLD-008** A candidate that cannot be read as UTF-8 text MUST make the search fail. (The source also opens files through a handle on the selected folder and rejects a candidate that stopped being a regular file; neither has a test.)

## 11. Sufficiency and model use

### 11.1 Decision

Metrics: `coverage` is 1.0 if the query is an exact term and some chunk contains
an alias; otherwise the share of the query's distinct lower-cased
white-space words found in some chunk's content or source. `kg_confidence` is
`min(1, mean concept score)`, 0 without concepts. `diversity` is the number of
distinct chunk labels.

| First matching rule | Class | Without `--answer`/`--force-rlm` | State |
|---------------------|-------|----------------------------------|-------|
| no chunks and no concepts | insufficient | return | `RlmInsufficient` |
| fewer than 3 chunks | insufficient | return | `RlmInsufficient` |
| coverage >= 0.7, confidence >= 0.5, diversity >= 2 | sufficient | return | `SearchOnly` |
| coverage >= 0.3 | needs synthesis | return | `SearchOnly` |
| coverage > 0 | needs expansion | return | `SearchOnly` |
| otherwise | insufficient | return | `RlmInsufficient` |

### 11.2 Model client

Order: `--role-config` file; otherwise `.terraphim/role-<role>.json`; otherwise
`OPENROUTER_API_KEY` (model `OPENROUTER_MODEL`, default
`qwen/qwen3-coder:free`; base URL `OPENROUTER_BASE_URL`; 120 s timeout);
otherwise `OLLAMA_BASE_URL` (model `OLLAMA_MODEL`, default `llama3.2:3b`);
otherwise none. `TERRAPHIM_GREP_MAX_TOKENS` (positive integer, default 8000)
caps the completion.

### 11.3 Requirements

- **GREP-3.1.3-LLM-001** The model MUST NOT be called unless `--answer` or `--force-rlm` is given, whatever credentials are in the environment.
- **GREP-3.1.3-LLM-002** `--search-only` MUST NOT build a model client.
- **GREP-3.1.3-LLM-003** The class and state MUST follow section 11.1. An insufficient result MUST NOT be sent to the model under `--answer` alone.
- **GREP-3.1.3-LLM-004** `--force-rlm` MUST send all chunks to the model whatever the class; question passages MUST be sent under either flag.
- **GREP-3.1.3-LLM-005** When synthesis is requested and no client is available, the program MUST return the chunks with `SearchOnly`, a null answer and an explanation saying no model client is configured, and MUST NOT fail.
- **GREP-3.1.3-LLM-006** The client MUST be chosen as in section 11.2.
- **GREP-3.1.3-LLM-007** With `--answer`, `answer.citations` MUST be built from the chunks sent (source, `line_start`, first 100 characters), not from the model's own list. A response that cannot be parsed MUST give a null answer, state `RlmSynthesis` and an explanation saying so.
- **GREP-3.1.3-LLM-008** With `--force-rlm` but not `--answer`, the answer MUST be null and the state `RlmSynthesis`.
- **GREP-3.1.3-LLM-009** A failed model request MUST be an error (exit 2).
- **GREP-3.1.3-LLM-010** `--kg-path` MUST take effect only when a client exists and the model was called; new concepts are written as `learned-<slug>.md`, existing files MUST NOT be overwritten, and a failure to extract or write MUST NOT fail the search.
- **GREP-3.1.3-LLM-011** In the "needs expansion" class with `--answer`, 3.1.3 appends all chunks a second time before the model call, so each appears twice in the prompt and the output (OQ-3).

## 12. Output contracts

### 12.1 Content mode JSON

One pretty-printed object. Field order is not significant.

| Field | Type | Meaning |
|-------|------|---------|
| `chunks` | array | See below, in the order of section 7.4 or 8.3. |
| `chunks[].content` | string | Lines joined with `\n`. |
| `chunks[].source` | string | Root-relative path. |
| `chunks[].line_start`, `.line_end` | integer or null | 1-based, inclusive. |
| `chunks[].relevance_score` | number | |
| `chunks[].haystack` | `"code"` or `"docs"` | |
| `answer` | null or `{answer: string, citations: [{source: string, line?: integer, excerpt: string}], confidence: number}` | `line` is omitted when unknown. |
| `concepts` | array of `{id: integer, name: string, display_value: string or null, score: number}` | |
| `sufficiency` | `"SearchOnly"`, `"RlmSynthesis"` or `"RlmInsufficient"` | |
| `sufficiency_explanation` | string | Wording is not normative. |
| `stats` | `{search_latency_ms: integer, rlm_latency_ms: integer or null, chunks_returned: integer, kg_hits: integer}` | |
| `skipped_files` | array of strings | |
| `matched_by` | `"phrase"` or `"question"` | `phrase` also when nothing was found. |
| `truncated` | boolean | |
| `matches_found` | integer | Lines (phrase) or ranked windows (question). |
| `matches_found_is_lower_bound` | boolean | |

- **GREP-3.1.3-OUT-001** Content mode `--json` MUST write one object with every field of section 12.1 present, including the empty and null ones.
- **GREP-3.1.3-OUT-002** `stats.chunks_returned` MUST equal the length of `chunks` and `stats.kg_hits` the length of `concepts`.
- **GREP-3.1.3-OUT-003** Files mode `--json` MUST write an array of `{path: string, score: integer}`; without matches, `[]`. Text mode MUST write one path per line.
- **GREP-3.1.3-OUT-004** Folder mode `--json` MUST write `{chunks: [...], partial: boolean}` with chunk objects as above, label `docs`, score 1.0.
- **GREP-3.1.3-OUT-005** Folder mode text MUST be `source:line: content` per chunk, or `No matching passages.`; when partial, a notice MUST go to standard error.
- **GREP-3.1.3-OUT-006** Content mode text MUST contain, in order: `=== Terraphim Grep Results ===`; latency, chunk count, KG hits, sufficiency and explanation; `=== Knowledge Graph Concepts ===` if any; `=== Retrieved Chunks ===` with `<i>. <source>:<line_start>` and content indented three spaces, if any; a `=== Skipped: N file(s) of 256 KiB or more, not searched ===` list if any; `=== Synthesised Answer ===` with citations if any.
- **GREP-3.1.3-OUT-007** In text mode, a cut phrase result MUST add `<shown> of [at least ]<found> matching lines shown. Use -n to see more.` to standard error.
- **GREP-3.1.3-OUT-008** In text mode, a question result MUST add `No exact match. Showing <r> of <n> passages ranked for the words of the question. Use --exact to turn this off.` to standard error.

## 13. Security, resources, updates and conformance

### 13.1 Requirements: security and bounds

- **GREP-3.1.3-SEC-001** Before content or files search of a directory root, the program MUST refuse (exit 2) a root whose path is not valid UTF-8, a tree containing an entry name that is not valid UTF-8, or any path where root, separator and relative part reach 4096 bytes. The check does not follow symbolic links, ignores ignore files, and skips `.git`, `node_modules`, `__pycache__`, `venv`, `.venv` and `target/{debug,release,rust-analyzer,criterion}`.
- **GREP-3.1.3-SEC-002** For a single-file root only that file MUST be checked.
- **GREP-3.1.3-SEC-003** A root that is the filesystem root or the user's home directory MUST be refused with exit 2. The refusal comes after the SEC-001 check of the whole tree (OQ-16). Version 3.1.3 breaks this rule when `HOME` goes through a symbolic link (OQ-17).
- **GREP-3.1.3-SEC-004** The content matcher MUST NOT read a file of 262144 bytes or more, also if the file grew after listing, and MUST survive concurrent truncation.
- **GREP-3.1.3-SEC-005** The crate's library and binary MUST NOT contain `unsafe` code.

### 13.2 Requirements: updates

- **GREP-3.1.3-UPD-001** `--check-update` MUST NOT install anything. It MUST exit 0 and print the status for up-to-date, available and package-managed copies; a failed check, for example an unreachable server, MUST exit 1. (The source would exit 2 if the updater returned an error instead of a failed status; no way to reach that was found.)
- **GREP-3.1.3-UPD-002** `--self-update` MUST exit 0 when updated or already current, and 1 when the check or installation fails or a package manager owns the copy; in the last case it MUST leave the binary unchanged and print the package manager's command.
- **GREP-3.1.3-UPD-003** No search MUST ever start an update.

### 13.3 Role and knowledge-graph proof

`scripts/probe_terraphim_grep_spec.py --binary <path>` builds a hermetic home,
configuration and corpus and runs the real binary. Its `role_ranking` probe uses
two roles over one corpus. Observed with the 3.1.3 oracle for the query
`concern`:

| Role | Vocabulary | Result (source: score) |
|------|------------|------------------------|
| Risk Role | `Risk` = concern, hazard | `a.txt` 6.5, `c.txt` 6.5, `b.txt` 2.0, `b.txt` 2.0 |
| Ops Role | `deploy` = concern | `a.txt` 5.5, `b.txt` 2.0 |
| none | empty | `b.txt` 1.0 |

### 13.4 Validation

| Area | Command or evidence |
|------|---------------------|
| All crate tests (warm validation, excludes benchmarks) | `cargo test --locked -p terraphim_grep --lib --tests --bins` |
| Lints (also compiles benchmark targets) | `cargo clippy -p terraphim_grep --all-targets -- -D warnings` |
| Benchmark runtime assertions | `fresh-target cargo test --locked -p terraphim_grep --benches` (separate lane, not warm validation) |
| Format | `cargo fmt --check` |
| Exit codes | `cargo test -p terraphim_grep --test exit_codes` |
| Question ranking golden vectors | `cargo test -p terraphim_grep --lib golden_` with `tests/fixtures/question_golden.json` |
| JSON and completeness | `cargo test -p terraphim_grep --test complete_results` |
| Role and vocabulary | `--test role_fallback`, `--test synonym_retrieval`, `--test alias_case` |
| Behaviour without a Rust test | `python3 scripts/probe_terraphim_grep_spec.py --binary <path>` |
| This document | `python3 scripts/check_terraphim_grep_spec.py` |

Rust evidence commands run under `fresh-target` where the host has it. Compile
caches (mbx) are allowed; test-result caches and retries are not evidence.
`--all-targets` includes the criterion benchmark `benches/hybrid_search.rs`,
whose test-mode run executes `.expect("search")` assertions; that runtime lane
is kept separately so warm test validation does not pay its cost.

Known limits of conformance evidence:

- `tests/e2e_smoke_openrouter.rs` needs a live model account; it was not used as evidence for any requirement.
- Status `Inspected` in the appendix means the behaviour was read from the source and has no automated check.
- Probes ran on Linux only. Files-mode scores are not specified.

## 14. Open questions and known defects

| Id | Observation at `a90c983` | Evidence | Question |
|----|--------------------------|----------|----------|
| OQ-1 | An extension filter widens the haystack. | `-H code 'needle *.md'` returns Markdown and all code; probe `extension_union` | Should filters narrow the haystack? |
| OQ-2 | `type:` is consumed but filters nothing; `!type:x` excludes everything. The README says `type:rust` filters apply. | probe `type_filter` | Implement or treat as text? |
| OQ-3 | Needs-expansion with `--answer` duplicates chunks. | `src/lib.rs`, `judge_results`, `chunks.extend(hybrid_results.to_chunks_for(query))`; not run with a model | Defect? |
| OQ-4 | Overlapping roots duplicate results in content mode but not in files mode or for questions. | probe `overlapping_roots` | Intended? |
| OQ-5 | `--files --paths <file>` does not match the file by name: `vis` gives nothing for `vis.txt`, `v` or `zz` give `.../vis.txt/`. | probe `files_on_file_root` | Should a file root match itself? |
| OQ-6 | A lone extension token (`*.rs`) finds nothing, while a lone `src/` is searched as text. | probe `lone_constraint` | Intended? |
| OQ-7 | Non-ASCII capitals are not folded: `école` does not find a line holding only `ÉCOLE`. | probe `unicode_case` | Full Unicode smart case? |
| OQ-8 | An unknown `--role` succeeds; the only trace is a log record. The user configuration's `default_role` is ignored without `--role`. | probe `unknown_role` | Warn or fail? |
| OQ-9 | When several `*_thesaurus.json` files qualify, the first in directory enumeration order is used. | `src/main.rs`, `find_default_thesaurus` | Sort the names? |
| OQ-10 | An empty or broken `.git` (or a `.jj`) above the root enables `.gitignore` but does not count as a repository for hidden files. | probe `gitignore_rules` | Use one repository test? |
| OQ-11 | The coverage metric counts filter tokens such as `*.md` as words, so filtered queries can get a different class. | `src/sufficiency_judge.rs`, `calculate_coverage` | Strip filters first? |
| OQ-12 | A single-file root with a plain query uses a different matcher call from directory roots and runs no literal retry. | `src/hybrid_searcher.rs`, `search_code` | Any observable difference beyond QRY-012 is unexplored. |
| OQ-13 | On older x86_64 Linux (for example Rocky Linux 9), the released 3.1.3 updater replaces a static musl program with the gnu build, which needs glibc 2.39; `terraphim-grep` needs 2.38. The workaround is the musl archive. | cto-executive-system release handoff 2026-12-28; terraphim-clients#717 | Should update choose a libc-compatible archive? RPM signing (#708) is packaging, outside the CLI contract. |
| OQ-14 | A typed `\n` matches a line break in a single-file root, and a backslash and an `n` in a directory root. | probe `line_break_query`; in `search_code` the first path calls `grep` and the second `multi_grep` | Should both roots agree? |
| OQ-15 | An exact term that holds a filter, such as `*.rs`, is still filtered in a directory root. A single-file root is right. | probe `exact_term_with_filter`; `search_code` adds `parsed.constraints` also when there are aliases | Defect against QRY-009. |
| OQ-16 | A forbidden root is refused only after the whole tree was checked for hostile names. `--paths /` did not end within 2 seconds. | `src/file_list.rs`, `CheckedRoot::folder` runs before `empty_picker`; the comment in `search_code` says that such a root "is not walked first" | Refuse before the check? |
| OQ-17 | The home directory is searched, with exit 0, when `HOME` holds a symbolic link and the search starts at the real path. | probe `forbidden_roots`; `FilePicker::new` of fff-search compares the two paths as text | Defect against SEC-003. |

## 15. Changes from 3.1.2 (`cc3d628`) to 3.1.3

| # | 3.1.2 behaviour | 3.1.3 behaviour | Commits | Tests | Requirements |
|---|-----------------|-----------------|---------|-------|--------------|
| 1 | `update`, `check-update` were subcommands; `--json update` updated | Commands only when alone; `--self-update`, `--check-update` added | 486aeb9, 8372013 | `src/command_line_tests.rs`, `tests/reserved_word_queries.rs` | CLI-004..006, 009 |
| 2 | `check-update` on a package-managed copy exited 1 | Exits 0 with instructions; `update` still refuses | f0ae97a | `tests/managed_check_update.rs` | UPD-001, 002 |
| 3 | Picker scan read git status; without concepts the order was retrieval order (modification and git recency), with concepts score, path, line | Own walk; always score, path, line | ac23097 | `tests/complete_results.rs`, `src/file_list.rs` | DSC-005, RANK-002 |
| 4 | At most 200 matches per file, silently | Up to `-n`; `truncated`, `matches_found`, lower bound, stderr notice | ac23097, 57a07dc, 9740980 | `tests/complete_results.rs` | RANK-005, 013, 014; OUT-007 |
| 5 | `--haystack all` listed code before docs | One order | ac23097 | `tests/complete_results.rs` | RANK-003 |
| 6 | `--files` added git boosts to order and score | Score without boosts, then path | ac23097 | `tests/complete_results.rs` | FIL-003 |
| 7 | Hidden files in a repository owned by another user depended on `safe.directory` (from the changelog, not reproduced) | Such a repository counts | ac23097, 69b2416 | `src/file_list.rs` | DSC-003 |
| 8 | A multi-word query with no phrase match returned nothing | Ranked passages; `--exact`; `matched_by` | 5fba312, 51ba28d, 251147f, 66df1d0 | `tests/question_search.rs`, `src/question.rs` | QST-001..011 |
| 9 | Exact-term lookup missed terms with non-ASCII capitals | Unicode lower-case lookup | 3bba0f6 | `tests/alias_case.rs` | CFG-009, QRY-008 |
| 10 | No preference for the whole canonical phrase | Canonical phrase bonus | 3bba0f6 | `tests/alias_case.rs` | RANK-009 |
| 11 | Equal scores of an identifier query ignored revisions | Revision order | 3bba0f6, 21bb067, f69b248, 40e4246 | `tests/alias_case.rs`, `src/hybrid_searcher.rs` | RANK-010 |
| 12 | Without concepts, several roots were pooled in root order, so the first root could use the whole limit | One order over all roots (score, path, line) | ac23097 | `tests/complete_results.rs` | RANK-004 |
| 13 | A larger candidate pool only when concepts matched | Also for an exact term or a record identifier | 3bba0f6 | `tests/alias_case.rs` | RANK-009, 010 |
| 14 | Matching lines with an identical context range were collapsed and not counted | Still one chunk; every line counted in `matches_found` | ac23097 | `tests/complete_results.rs` | RANK-006, 013 |

### 15.1 Unchanged since 3.1.2

Checked by reading `cc3d628` beside `a90c983`; the two binaries were not run side by side.

| Behaviour | Note |
|-----------|------|
| Constraint grammar and its use for directory and single-file roots | Same `parse_grep_query` calls and filter steps |
| Exact-term alias pattern groups and smart case | Same function |
| Concept matching and the own-file, defining-line and concept boosts | Only the canonical-phrase term is new (row 10) |
| Path guard | 3.1.2 already checked every root; 3ebe496 is a refactor with two added tests |
| Text files holding NUL bytes are searched | 3.1.2 kept them too; the new walk preserves this |
| A typed `\n` matches a line break in a single-file root | 9740980 keeps the 3.1.2 output |
| Context lines around a match | Now read from the file by the program; same intended range |
| File-name search in folders of any size | The files are now handed to the matcher in groups |

Query processing order in 3.1.3: role and vocabulary; concept match on the whole
query; exact-term and record-identifier decisions; constraint parsing (plain
queries only); discovery; matching; boost; total order; cut to `-n`; question
handling if nothing matched; otherwise sufficiency and optional synthesis.

## 16. Validation provenance and external research (2026-12-28)

This specification is checked with live commands and the real binary, not with
reused test passes or cached verdicts.

- **Released source pin**: cto-executive-system's `2026-12-26-terraphim-grep-fixes-release`
  handoff (commit 6f5f8060) records released 3.1.3 source Gitea `f0ae97a0`
  and GitHub tag `v3.1.3` at `536bcabe` (tree `9d893698`; Gitea has no `v3.1.3`
  tag; the earlier tag tree 78803274 was moved with the #710 fix). On 2026-12-28
  `git diff --quiet f0ae97a0 a90c983 -- crates/terraphim_grep Cargo.toml Cargo.lock`
  exited 0: the grep crate, manifest and lock file specified here are identical
  in released 3.1.3 and main `a90c983`. That handoff also reports the updater
  defect on older Linux (OQ-13) and RPM signing (#708), which are not
  grep-search behaviour.
- **Empirical defect validation**: cto-executive-system
  `research/2026-12-01-trim2-vs-terraphim-grep/RESULTS-2026-12-26.md` recorded
  defects #676 (200 matches per file and mtime order), #677 (reserved words
  `update`/`help`) and #678 (git status and time dependence), and motivated the
  3.1.3 question ranking (term split, rare-term weight, BM25, RRF). The probes
  `order_ignores_mtime`, `reserved_words_as_queries` and `question_fallback`
  add independent real-binary checks for those scenarios; the Rust tests and
  question golden vectors remain the primary evidence.
- **No reused passes as evidence**: the Subrosa test-habit research
  (cto-executive-system, 2026-12-28) found that a reused pass can be reported
  for a changed or failing test. The probe harness creates a fresh
  `tempfile.mkdtemp` fixture under `TMPDIR` or `/dev/shm`, runs the binary live
  and deletes it; no result is taken from a build or test cache.
- **Validation reporting**: following the OpenProse review
  (cto-executive-system, 2026-12-27), mandatory results and open defects are
  reported before aggregate counts. The probe run repeats three times with
  identical output (25/25) and the open questions OQ-1 to OQ-13 stay visible
  beside the 115/115 traceability count. Lessons 192-193 from that review
  (more candidates can lower complete results; name the stage that lost the
  evidence) remain open evaluation actions for retrieval, not conformance
  requirements.
- **Recorded validation at `a90c983` / released `f0ae97a0`**: checker
  115/115 requirements and 0 errors; probes 25/25 when the three research
  probes were added (run three times, identical output); `cargo test
  --locked -p terraphim_grep --all-targets` 23 suites, 257 passed; clippy and
  fmt clean; independent gpt-5.6-sol structural review 5/5.
- **Validation command update (2026-12-28)**: warm validation now uses
  `fresh-target cargo test --locked -p terraphim_grep --lib --tests --bins`
  (23.6 s measured, 257 passed) instead of `--all-targets` (53.7 s, which spent
  33.5 s in the criterion benchmark target). The dated `--all-targets` record
  above is kept as the evidence of that earlier run. The benchmark runtime
  assertions stay covered separately by
  `fresh-target cargo test --locked -p terraphim_grep --benches`.

## Appendix A. Traceability

Verification entries are `path::test_function` (paths relative to
`crates/terraphim_grep`), `probe:<name>` (in
`scripts/probe_terraphim_grep_spec.py`) or `inspection`. Status is `Tested`
(Rust test), `Probed` (real binary only) or `Inspected` (source reading only).
A `Tested` requirement can be broader than its test; the test named is the
closest evidence.

| Requirement | Statement summary | Source symbol/file | Verification test/fixture | Status |
|---|---|---|---|---|
| GREP-3.1.3-CLI-001 | Options, aliases, defaults | `src/main.rs::Args` | `probe:usage_errors` | Probed |
| GREP-3.1.3-CLI-002 | One query; missing query is an error | `src/main.rs::run` | `probe:usage_errors` | Probed |
| GREP-3.1.3-CLI-003 | --paths takes following words | `src/main.rs::Args` | `src/command_line_tests.rs::a_word_after_paths_is_a_path_reserved_or_not` | Tested |
| GREP-3.1.3-CLI-004 | Bare reserved words are commands | `src/main.rs::decide` | `src/command_line_tests.rs::bare_update_updates`; `probe:reserved_words_as_queries` | Tested |
| GREP-3.1.3-CLI-005 | Reserved words are queries otherwise | `src/main.rs::decide` | `tests/reserved_word_queries.rs::update_is_a_query_beside_other_arguments` | Tested |
| GREP-3.1.3-CLI-006 | Update flags are exclusive | `src/main.rs::Args` | `src/command_line_tests.rs::update_flags_stand_alone` | Tested |
| GREP-3.1.3-CLI-007 | --search-only conflicts | `src/main.rs::Args` | `probe:usage_errors` | Probed |
| GREP-3.1.3-CLI-008 | --folder conflicts, --source requires | `src/main.rs::Args` | `probe:usage_errors` | Probed |
| GREP-3.1.3-CLI-009 | Help text | `src/main.rs::Args` | `tests/reserved_word_queries.rs::help_explains_the_reserved_words` | Tested |
| GREP-3.1.3-CLI-010 | Mode selection order | `src/main.rs::run` | `probe:project_roles` | Probed |
| GREP-3.1.3-EXIT-001 | Content mode 0 or 1 | `src/main.rs::run` | `tests/exit_codes.rs::exits_one_when_the_haystack_excludes_every_match` | Tested |
| GREP-3.1.3-EXIT-002 | Files mode exit 1 | `src/main.rs::run` | `tests/file_search.rs::files_mode_exits_one_when_nothing_matches` | Tested |
| GREP-3.1.3-EXIT-003 | Folder mode exit 0 without match | `src/main.rs::run` | `probe:folder_limits` | Probed |
| GREP-3.1.3-EXIT-004 | Errors exit 2 on stderr | `src/main.rs::main` | `probe:error_stream_with_json` | Probed |
| GREP-3.1.3-EXIT-005 | Stream separation | `src/main.rs::run` | `tests/complete_results.rs::text_output_reports_a_cut_on_stderr_only` | Tested |
| GREP-3.1.3-EXIT-006 | Default log filter on stderr | `src/main.rs::init_tracing` | `probe:default_logging_on_stderr` | Probed |
| GREP-3.1.3-CFG-001 | Role resolution | `src/main.rs::determine_role_name` | `src/main.rs::explicit_thesaurus_bypasses_ambiguous_role_error` | Tested |
| GREP-3.1.3-CFG-002 | Ambiguous project roles | `src/main.rs::resolve_role_name` | `probe:project_roles` | Probed |
| GREP-3.1.3-CFG-003 | Vocabulary order | `src/main.rs::resolve_thesaurus` | `tests/role_fallback.rs::project_thesaurus_still_takes_precedence_over_the_user_role` | Tested |
| GREP-3.1.3-CFG-004 | Role-scoped thesaurus files | `src/main.rs::find_default_thesaurus` | `tests/role_fallback.rs::a_thesaurus_file_for_another_role_does_not_replace_the_requested_role` | Tested |
| GREP-3.1.3-CFG-005 | User configuration role | `src/main.rs::thesaurus_from_user_role` | `tests/role_fallback.rs::role_shortname_loads_the_user_role_thesaurus` | Tested |
| GREP-3.1.3-CFG-006 | No vocabulary is not an error | `src/main.rs::resolve_thesaurus` | `probe:unknown_role` | Probed |
| GREP-3.1.3-CFG-007 | Markdown knowledge graph | `src/main.rs::build_kg_thesaurus` | `src/main.rs::build_kg_thesaurus_reads_concepts_and_synonyms` | Tested |
| GREP-3.1.3-CFG-008 | Thesaurus JSON loading | `terraphim_automata::load_thesaurus` | `inspection` | Inspected |
| GREP-3.1.3-CFG-009 | Key normalisation | `terraphim_types::NormalizedTermValue` | `tests/alias_case.rs::cyrillic_queries_prefer_a_whole_canonical_phrase_before_the_result_limit` | Tested |
| GREP-3.1.3-CFG-010 | Minimum pattern length | `terraphim_automata::find_matches` | `inspection` | Inspected |
| GREP-3.1.3-QRY-001 | Literal content search | `src/collector.rs::Collector::grep_options` | `probe:constraints` | Probed |
| GREP-3.1.3-QRY-002 | Smart case | `src/hybrid_searcher.rs::alias_grep_patterns` | `tests/alias_case.rs::plain_query_without_thesaurus_keeps_smart_case` | Tested |
| GREP-3.1.3-QRY-003 | Words form one phrase | `src/hybrid_searcher.rs::HybridSearcher::search_code` | `probe:constraints` | Probed |
| GREP-3.1.3-QRY-004 | File constraints | `src/hybrid_searcher.rs::HybridSearcher::search_code` | `probe:constraints` | Probed |
| GREP-3.1.3-QRY-005 | Extension union with haystack | `src/hybrid_searcher.rs::haystack_constraints` | `probe:extension_union` | Probed |
| GREP-3.1.3-QRY-006 | type: filters nothing | `src/hybrid_searcher.rs::HybridSearcher::search_code` | `probe:type_filter` | Probed |
| GREP-3.1.3-QRY-007 | Constraint-only queries | `src/hybrid_searcher.rs::HybridSearcher::search_code` | `probe:lone_constraint` | Probed |
| GREP-3.1.3-QRY-008 | Alias expansion | `src/hybrid_searcher.rs::exact_query_aliases` | `tests/synonym_retrieval.rs::retrieval_includes_aliases_beyond_the_presentation_limit` | Tested |
| GREP-3.1.3-QRY-009 | No constraint syntax in exact terms | `src/hybrid_searcher.rs::HybridSearcher::search_code` | `tests/synonym_retrieval.rs::expanded_alias_and_canonical_text_are_literal_not_query_constraints`; `probe:exact_term_with_filter` | Tested |
| GREP-3.1.3-QRY-010 | No expansion of compound queries | `src/hybrid_searcher.rs::exact_term` | `tests/synonym_retrieval.rs::compound_user_queries_retain_filters_without_synonym_expansion` | Tested |
| GREP-3.1.3-QRY-011 | Vocabulary only widens recall | `src/hybrid_searcher.rs::alias_grep_patterns` | `tests/alias_case.rs::thesaurus_results_are_a_superset_of_plain_results_for_mixed_aliases` | Tested |
| GREP-3.1.3-QRY-012 | Single-file constraints | `src/hybrid_searcher.rs::HybridSearcher::search_code` | `tests/single_file_search.rs::file_filters_match_the_existing_directory_query_semantics` | Tested |
| GREP-3.1.3-DSC-001 | Root kinds | `src/hybrid_searcher.rs::HybridSearcher::search_code` | `tests/single_file_search.rs::explicit_symlink_and_socket_are_refused` | Tested |
| GREP-3.1.3-DSC-002 | Walk rules | `src/file_list.rs::list_files` | `src/file_list.rs::listing_is_unchanged_for_every_kind_of_repository` | Tested |
| GREP-3.1.3-DSC-003 | Hidden only in a repository | `src/file_list.rs::is_in_git_repository` | `probe:gitignore_rules` | Probed |
| GREP-3.1.3-DSC-004 | Ignore files | `src/file_list.rs::list_files` | `src/file_list.rs::listing_below_an_empty_dot_git_is_unchanged` | Tested |
| GREP-3.1.3-DSC-005 | No git status | `src/file_list.rs::list_files` | `tests/complete_results.rs::a_search_does_not_read_the_git_status_of_the_repository` | Tested |
| GREP-3.1.3-DSC-006 | Searched file kinds, lockfiles | `src/hybrid_searcher.rs::is_searchable` | `probe:file_kinds` | Probed |
| GREP-3.1.3-DSC-007 | Size bound and skipped files | `src/hybrid_searcher.rs::skipped_by_size` | `tests/mmap_bound.rs::files_at_the_mmap_threshold_are_skipped_and_reported` | Tested |
| GREP-3.1.3-DSC-008 | Haystacks and labels | `src/hybrid_searcher.rs::path_matches_haystack` | `src/hybrid_searcher.rs::haystack_classifies_source_docs_and_lockfiles` | Tested |
| GREP-3.1.3-DSC-009 | Explicit single file | `src/file_list.rs::CheckedRoot::parent_of_file` | `tests/single_file_search.rs::multiple_explicit_files_do_not_add_unselected_siblings` | Tested |
| GREP-3.1.3-DSC-010 | Several and overlapping roots | `src/hybrid_searcher.rs::HybridSearcher::search_phrase` | `probe:overlapping_roots` | Probed |
| GREP-3.1.3-DSC-011 | source is root-relative | `src/collector.rs::Collector::add_results` | `tests/single_file_search.rs::unicode_filename_and_nested_relative_input_retain_actual_source` | Tested |
| GREP-3.1.3-RANK-001 | Base score and boosted score | `src/collector.rs::Collector::keep_first` | `src/hybrid_searcher.rs::search_without_thesaurus_keeps_base_scores` | Tested |
| GREP-3.1.3-RANK-002 | Deterministic order | `src/hybrid_searcher.rs::by_relevance_then_place` | `tests/complete_results.rs::modification_times_do_not_change_the_chunks`; `probe:order_ignores_mtime`; `probe:root_order_breaks_ties` | Tested |
| GREP-3.1.3-RANK-003 | One order for code and docs | `src/lib.rs::GrepResult` | `tests/alias_case.rs::newest_revision_ranks_first_across_code_and_documents` | Tested |
| GREP-3.1.3-RANK-004 | One limit | `src/hybrid_searcher.rs::HybridSearcher::search_phrase` | `tests/complete_results.rs::several_roots_share_one_limit_and_one_order` | Tested |
| GREP-3.1.3-RANK-005 | Per-file matches up to -n | `src/collector.rs::Collector::matches_per_file` | `tests/complete_results.rs::one_file_returns_as_many_matches_as_the_limit_allows` | Tested |
| GREP-3.1.3-RANK-006 | Context ranges | `src/collector.rs::Collector::keep_first` | `tests/complete_results.rs::identical_context_chunks_do_not_use_up_the_limit`; `tests/complete_results.rs::a_match_over_two_lines_ends_at_its_last_line`; `probe:line_break_query` | Tested |
| GREP-3.1.3-RANK-007 | Concept own file first | `src/hybrid_searcher.rs::kg_boost` | `src/hybrid_searcher.rs::concept_own_file_ranks_first_at_small_max_results` | Tested |
| GREP-3.1.3-RANK-008 | Word boundaries | `src/hybrid_searcher.rs::has_concept_boundaries` | `src/hybrid_searcher.rs::kg_boost_does_not_match_concept_embedded_in_larger_word` | Tested |
| GREP-3.1.3-RANK-009 | Boost formula, canonical phrase | `src/hybrid_searcher.rs::kg_boost` | `probe:role_ranking` | Probed |
| GREP-3.1.3-RANK-010 | Revision order | `src/hybrid_searcher.rs::break_record_ties` | `tests/alias_case.rs::numbered_amendment_breaks_identifier_ties_before_the_limit` | Tested |
| GREP-3.1.3-RANK-011 | Role changes ranking | `src/main.rs::resolve_thesaurus` | `probe:role_ranking` | Probed |
| GREP-3.1.3-RANK-012 | No vocabulary, no boost | `src/hybrid_searcher.rs::HybridSearcher::search_phrase` | `src/hybrid_searcher.rs::search_without_thesaurus_keeps_base_scores` | Tested |
| GREP-3.1.3-RANK-013 | truncated invariant | `src/hybrid_searcher.rs::SearchTruncation` | `tests/complete_results.rs::json_reports_whether_matches_were_left_out` | Tested |
| GREP-3.1.3-RANK-014 | Lower bound | `src/collector.rs::Collector::add_results` | `tests/complete_results.rs::the_count_per_file_is_a_lower_bound_only_beyond_its_limit` | Tested |
| GREP-3.1.3-RANK-015 | -n 0 | `src/hybrid_searcher.rs::HybridSearcher::search_phrase` | `probe:zero_limit` | Probed |
| GREP-3.1.3-QST-001 | Question conditions | `src/passages.rs::Question::parse` | `src/passages.rs::a_question_needs_three_words_and_two_that_are_searched_for`; `probe:question_fallback` | Tested |
| GREP-3.1.3-QST-002 | --exact | `src/main.rs::run` | `tests/question_search.rs::exact_turns_the_question_off` | Tested |
| GREP-3.1.3-QST-003 | Same files and filters | `src/passages.rs::matching_files` | `tests/question_search.rs::a_question_searches_the_files_of_the_phrase_search` | Tested |
| GREP-3.1.3-QST-004 | Terms | `src/question.rs::question_terms` | `src/question.rs::golden_terms` | Tested |
| GREP-3.1.3-QST-005 | Joined ranking | `src/question.rs::WindowIndex::joined_ranking` | `src/question.rs::golden_joined_order` | Tested |
| GREP-3.1.3-QST-006 | Budget, order, limit | `src/question.rs::WindowIndex::choose` | `tests/question_search.rs::passages_fill_the_token_budget_and_do_not_exceed_it` | Tested |
| GREP-3.1.3-QST-007 | Question counts | `src/lib.rs::TerraphimGrep::question_outcome` | `tests/question_search.rs::a_question_returns_the_passage_that_holds_its_words` | Tested |
| GREP-3.1.3-QST-008 | Nothing returnable | `src/lib.rs::TerraphimGrep::question_outcome` | `tests/question_search.rs::a_passage_over_the_budget_is_reported_and_not_returned` | Tested |
| GREP-3.1.3-QST-009 | Each file once | `src/passages.rs::matching_files` | `tests/question_search.rs::several_roots_give_one_ranking_and_each_file_once` | Tested |
| GREP-3.1.3-QST-010 | Changed files | `src/question.rs::Needles::text_of` | `src/passages.rs::a_file_that_changes_between_the_reads_gives_no_wrong_passage` | Tested |
| GREP-3.1.3-QST-011 | No passages in other modes | `src/main.rs::run` | `tests/question_search.rs::file_name_and_folder_searches_do_not_rank_passages` | Tested |
| GREP-3.1.3-FIL-001 | Name search only | `src/hybrid_searcher.rs::search_file_names` | `tests/file_search.rs::files_mode_ranks_fuzzy_name_matches` | Tested |
| GREP-3.1.3-FIL-002 | Roots and listed files | `src/hybrid_searcher.rs::search_file_names` | `probe:files_on_file_root` | Probed |
| GREP-3.1.3-FIL-003 | Order by score then path | `src/hybrid_searcher.rs::search_file_names` | `tests/complete_results.rs::file_names_order_by_score_then_path_whatever_the_git_state` | Tested |
| GREP-3.1.3-FIL-004 | Absolute, deduplicated, limited | `src/hybrid_searcher.rs::search_file_names` | `tests/file_search.rs::files_mode_deduplicates_overlapping_roots` | Tested |
| GREP-3.1.3-FIL-005 | git: constraint | `src/hybrid_searcher.rs::needs_git_status` | `tests/complete_results.rs::a_git_status_constraint_selects_file_names_by_status` | Tested |
| GREP-3.1.3-FLD-001 | Input validation | `src/folder.rs::search` | `probe:folder_limits` | Probed |
| GREP-3.1.3-FLD-002 | Note extensions | `src/folder.rs::is_note` | `tests/folder_search.rs::searches_literal_visible_notes_and_text_in_stable_order_and_reports_exact_cap` | Tested |
| GREP-3.1.3-FLD-003 | Hidden, ignored, symlinked | `src/folder.rs::search` | `tests/folder_search.rs::searches_literal_visible_notes_and_text_in_stable_order_and_reports_exact_cap` | Tested |
| GREP-3.1.3-FLD-004 | Literal case-insensitive | `src/folder.rs::search` | `tests/folder_search.rs::searches_literal_visible_notes_and_text_in_stable_order_and_reports_exact_cap` | Tested |
| GREP-3.1.3-FLD-005 | Order and partial | `src/folder.rs::search` | `tests/folder_search.rs::searches_literal_visible_notes_and_text_in_stable_order_and_reports_exact_cap` | Tested |
| GREP-3.1.3-FLD-006 | HTML comments | `src/folder.rs::visible_note_line` | `tests/folder_search.rs::planned_tasks_keep_their_visible_line_and_comments_stay_private_on_reopen` | Tested |
| GREP-3.1.3-FLD-007 | --source | `src/folder.rs::search_folder_source` | `probe:folder_limits` | Probed |
| GREP-3.1.3-FLD-008 | Unreadable candidates, confinement | `src/folder.rs::search` | `tests/folder_search.rs::empty_differs_from_invalid_unreadable_and_missing` | Tested |
| GREP-3.1.3-LLM-001 | No model without opt-in | `src/lib.rs::TerraphimGrep::rlm_requested` | `src/lib.rs::needs_synthesis_without_answer_skips_llm` | Tested |
| GREP-3.1.3-LLM-002 | --search-only builds no client | `src/main.rs::run` | `tests/search_only_flag.rs::search_only_skips_llm_client_with_openrouter_key_present` | Tested |
| GREP-3.1.3-LLM-003 | Sufficiency classes | `src/sufficiency_judge.rs::SufficiencyJudge::judge_with_aliases` | `src/sufficiency_judge.rs::test_judge_with_metrics_reports_measurements` | Tested |
| GREP-3.1.3-LLM-004 | --force-rlm | `src/lib.rs::TerraphimGrep::search_with_rlm` | `src/lib.rs::force_rlm_without_answer_invokes_llm` | Tested |
| GREP-3.1.3-LLM-005 | No client degrades | `src/lib.rs::TerraphimGrep::search_with_rlm_fallback` | `src/lib.rs::force_rlm_without_client_returns_search_only_explanation` | Tested |
| GREP-3.1.3-LLM-006 | Client choice | `src/main.rs::build_llm_for_role` | `inspection` | Inspected |
| GREP-3.1.3-LLM-007 | Citations and parse failure | `src/lib.rs::TerraphimGrep::search_with_rlm_fallback` | `src/lib.rs::needs_synthesis_with_answer_parse_failure_explains_no_answer_object` | Tested |
| GREP-3.1.3-LLM-008 | force-rlm without answer | `src/lib.rs::TerraphimGrep::search_with_rlm_fallback` | `src/lib.rs::force_rlm_without_answer_explains_no_structured_answer_requested` | Tested |
| GREP-3.1.3-LLM-009 | Model failure exits 2 | `src/lib.rs::TerraphimGrep::search_with_rlm_fallback` | `inspection` | Inspected |
| GREP-3.1.3-LLM-010 | Concept curation | `src/kg_curation.rs::KgCurationRlm` | `tests/kg_curation_integration.rs::test_persist_concepts_skips_existing` | Tested |
| GREP-3.1.3-LLM-011 | Duplicate chunks on expansion | `src/lib.rs::TerraphimGrep::judge_results` | `inspection` | Inspected |
| GREP-3.1.3-OUT-001 | Content JSON fields | `src/main.rs::JsonOutput` | `probe:json_fields` | Probed |
| GREP-3.1.3-OUT-002 | Counts match arrays | `src/lib.rs::GrepStats` | `probe:json_fields` | Probed |
| GREP-3.1.3-OUT-003 | Files output | `src/hybrid_searcher.rs::FileMatch` | `tests/file_search.rs::files_mode_json_reports_path_and_score` | Tested |
| GREP-3.1.3-OUT-004 | Folder JSON | `src/folder.rs::FolderSearchResult` | `tests/folder_search.rs::searches_literal_visible_notes_and_text_in_stable_order_and_reports_exact_cap` | Tested |
| GREP-3.1.3-OUT-005 | Folder text | `src/main.rs::run` | `probe:folder_limits` | Probed |
| GREP-3.1.3-OUT-006 | Content text sections | `src/main.rs::print_results` | `probe:text_output` | Probed |
| GREP-3.1.3-OUT-007 | Cut notice | `src/main.rs::cut_notice` | `tests/complete_results.rs::text_output_reports_a_cut_on_stderr_only` | Tested |
| GREP-3.1.3-OUT-008 | Question notice | `src/main.rs::question_notice` | `tests/question_search.rs::a_question_returns_the_passage_that_holds_its_words` | Tested |
| GREP-3.1.3-SEC-001 | Path guard | `src/path_guard.rs::reject_hostile_tree` | `tests/path_guard_hostile_tree.rs::invalid_name_is_refused_by_code_search` | Tested |
| GREP-3.1.3-SEC-002 | Single file guard | `src/path_guard.rs::reject_hostile_tree` | `tests/path_guard_hostile_tree.rs::a_selected_file_with_an_invalid_name_is_refused` | Tested |
| GREP-3.1.3-SEC-003 | Home and filesystem root | `src/file_list.rs::empty_picker` | `probe:forbidden_roots` | Probed |
| GREP-3.1.3-SEC-004 | Bounded reads | `src/hybrid_searcher.rs::no_mmap_budget` | `tests/mmap_bound.rs::search_survives_concurrent_truncation_of_a_large_file` | Tested |
| GREP-3.1.3-SEC-005 | No unsafe code | `src/lib.rs` | `inspection` | Inspected |
| GREP-3.1.3-UPD-001 | check-update | `src/main.rs::handle_update_command` | `probe:failed_check` | Probed |
| GREP-3.1.3-UPD-002 | self-update | `src/main.rs::classify_update_status` | `tests/managed_check_update.rs::an_update_refuses_and_leaves_the_binary_alone` | Tested |
| GREP-3.1.3-UPD-003 | Search never updates | `src/main.rs::decide` | `tests/reserved_word_queries.rs::update_is_a_query_beside_other_arguments` | Tested |
