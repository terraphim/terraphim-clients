# fff-search 0.11.0: formal specification

| Item | Value |
|------|-------|
| Product | `fff-search` Rust library (`fff_search`) |
| Version | 0.11.0 |
| Packaged crate checksum (SHA-256) | `a80ed5bdfa89cc81cb314374a4460da880d68e4c81d9574a587f28757a9c943e` |
| Packaged VCS commit | `95fd777c2529fc7b4d7572dabff64cc07268f2c5` (path `crates/fff-core`) |
| Source authority | Exact unpacked crates.io package `fff-search-0.11.0` and packaged `Cargo.lock` |
| Tracking | terraphim-clients#725 |

Audience: independent reimplementers and conformance-test authors.
Where this document and its pinned source disagree, the pinned source wins and
this document has a defect. No later release or installed executable changes
this specification's authority.

## 1. Reading rules and conformance classes

The key words MUST, MUST NOT, SHOULD and MAY are normative.
They require compatibility with release 0.11.0, not a promise about later releases.

Each requirement carries one class:

- **Public**: externally reachable Rust API or its immediate caller contract.
- **Behaviour**: observable 0.11.0 behaviour needed for strict behavioural compatibility.
- **Internal**: an optimisation or representation observation. An alternative is valid when stated outputs remain conformant.
- **Defect**: a source-level defect or contradiction. Tests distinguish strict 0.11.0 compatibility from repaired behaviour.
- **Open**: evidence in this package is insufficient for a stronger rule.

Citations are relative to the package root. `file:function` names a containing function; `file:a-b` gives inclusive line ranges.

Normative IDs have the form `FFF-0.11.0-<AREA>-<3 digits>`.
No requirement in the defect class is promoted to a stable upstream promise.

## 2. Provenance and normative inputs

- **FFF-0.11.0-PROV-001**: Public. A conformant reference run MUST identify Cargo package `fff-search`, version `0.11.0`, library crate `fff_search`, Rust edition 2024 and crate type `rlib`. (`Cargo.toml:12-18,44-47`)
- **FFF-0.11.0-PROV-002**: Public. The authoritative archive MUST have SHA-256 `a80ed5bdfa89cc81cb314374a4460da880d68e4c81d9574a587f28757a9c943e`. This equals the checksum supplied from terraphim-clients `Cargo.lock` and the locally verified `.crate` checksum.
- **FFF-0.11.0-PROV-003**: Behaviour. The package metadata records VCS commit `95fd777c2529fc7b4d7572dabff64cc07268f2c5` and VCS path `crates/fff-core`. This is provenance, not an independent source input. (`.cargo_vcs_info.json:1-6`)
- **FFF-0.11.0-PROV-004**: Behaviour. Behavioural citations MUST resolve against the unpacked package and its packaged `Cargo.lock`, not against a workspace checkout, installed executable or newer registry version.
- **FFF-0.11.0-PROV-005**: Behaviour. The default locked dependency set relevant to matching includes `fff-query-parser` 0.11.0, `fff-grep` 0.11.0, `neo_frizbee` 0.13.3, `ignore` 0.4.25 and `notify` 9.0.0-rc.4. (`Cargo.lock:440-477,810-825,1094-1133`)
- **FFF-0.11.0-PROV-006**: Open. Dependency internals are outside the permitted implementation authority. Their exact primitive algorithms MUST NOT be inferred from this specification alone; identified delegation points are explicit open questions in section 19.
- **FFF-0.11.0-PROV-007**: Behaviour. The package is MIT-licensed and provides a library, tests and benchmarks, not a declared binary target. (`Cargo.toml:23-25,44-47,157-181`)

## 3. Scope, feature set and non-goals

Supported facilities are filesystem indexing, live updates, fuzzy file and directory search, persistent access history, query history, git status and recency, literal/regex/fuzzy content search, multi-literal content search and filtered watch subscriptions. (`src/lib.rs:11-25`)

- **FFF-0.11.0-SCOPE-001**: Behaviour. An implementation MUST support omitted persistence by leaving the shared frecency and query stores uninitialised or disabled. Persistence is optional in the documented construction sequence. (`src/lib.rs:45-68`; `src/shared.rs:437-540`)
- **FFF-0.11.0-SCOPE-002**: Public. The public construction API MUST support synchronous `FilePicker::new` plus `collect_files`, and asynchronous `new_with_shared_state`; the former alone performs no walk and installs no watcher. (`src/file_picker.rs:871-875,938-1009,1011-1071`)
- **FFF-0.11.0-SCOPE-003**: Behaviour. File search MUST exclude tombstoned entries from normal results and report live counts separately from allocated index slots. (`src/types.rs:45-53`; `src/file_picker.rs:738-758`; `src/score.rs:954-969`)
- **FFF-0.11.0-SCOPE-004**: Behaviour. Grep MUST operate on current file contents, using indexed metadata and optional bigram candidates only to choose reads. It is not a static result cache. (`src/file_picker.rs:1389-1448`; `src/grep/grep.rs:621-644`)
- **FFF-0.11.0-SCOPE-005**: Behaviour. Implementations MUST NOT claim a standalone CLI, network service, document database, parser for programming languages or full-text relevance engine from this crate. No such public subsystem exists in `src/lib.rs:106-177`.
- **FFF-0.11.0-SCOPE-006**: Behaviour. The optional definition classifier MUST be treated as a heuristic annotation, not syntax-tree analysis. (`src/grep/classify.rs:1-13`)
- **FFF-0.11.0-SCOPE-007**: Open. SIMD acceleration, allocator tuning, zlob and performance numbers are implementation choices. Conformance MUST be based on observable selection, scores and ordering, not the performance claims in `README.md:21-25`.
- **FFF-0.11.0-SCOPE-008**: Behaviour. Constraints named size or timing in the README MUST NOT be invented as query features. The constraint evaluator handles extension, glob, path segment, file path, text, git status and negation; `FileType`, `Parts` and `Exclude` pass through there. (`README.md:19`; `src/index/constraints.rs:311-356`)

## 4. Terminology and crate boundaries

| Term | Meaning |
|---|---|
| base path | picker root, converted from a relative path against the process current directory |
| relative path | UTF-8 string beneath base path, `/`-canonical on every platform |
| base region | entries created by the latest completed full scan |
| overflow region | watcher-added entries in a separate arena, reserved for 1024 extra slots |
| live | not tombstoned; deletion retains the slot and marks `DELETED` |
| indexable | non-binary, non-empty and at most 2 MiB at scan partitioning time |
| frecency | rounded time-decayed access score plus modification score |
| combo boost | boost from the last file selected for the same raw query and project |
| bigram candidate | conservative prefilter bit; content matching remains authoritative |
| watch subscription | external filtered callback registry, distinct from the OS watcher |

- **FFF-0.11.0-API-001**: Public. A compatible library MUST expose root modules `shared`, `file_picker`, `dbs`, `git`, `git_recency`, `grep`, `log`, `path_utils`, `types`, `constants`, `rescan_stats` and `watch`, with the root re-exports in `src/lib.rs:106-177`.
- **FFF-0.11.0-API-002**: Public. `fff_query_parser::*` MUST be re-exported at the root. Parser type definitions and lexical productions belong to that dependency rather than this crate. (`src/lib.rs:177`)
- **FFF-0.11.0-API-003**: Public. `Result<T>` MUST alias `std::result::Result<T, Error>`, and `Error` MUST be non-exhaustive. (`src/error.rs:3-5,130`)
- **FFF-0.11.0-API-004**: Public. Search indexing internals `index`, `scan`, `score`, `walk`, `stable_vec`, `sort_buffer`, `ignore`, `simd_path` and thread-pool modules MUST remain non-public except for the explicit doc-hidden benchmark exports. (`src/lib.rs:145-166`)
- **FFF-0.11.0-API-005**: Public. `bigram_filter` and `simd_string_utils` are doc-hidden benchmark surfaces and MUST NOT be presented as compatibility-guaranteed APIs. (`src/lib.rs:147-153`)
- **FFF-0.11.0-API-006**: Public. `ArenaPtr` appears in public signatures although its defining module is crate-private. Clients MUST be able to use those signatures through inference; no stable external path for naming `ArenaPtr` is established. (`src/lib.rs:162-165`; `src/file_picker.rs:720-721,1631-1637`; `src/simd_path.rs:8-49`)

### 4.1 Picker and search signatures

The following forms are normative; lifetimes and return references follow `src/file_picker.rs`:

```rust
pub enum FFFMode { Neovim, Ai }                 // default Neovim
pub struct FuzzySearchOptions<'a> {
    pub max_threads: usize,
    pub current_file: Option<&'a str>,
    pub project_path: Option<&'a Path>,
    pub combo_boost_score_multiplier: i32,
    pub min_combo_count: u32,
    pub pagination: PaginationArgs,
}
pub struct FilePickerOptions {
    pub base_path: String,
    pub enable_mmap_cache: bool,
    pub enable_content_indexing: bool,
    pub mode: FFFMode,
    pub cache_budget: Option<ContentCacheBudget>,
    pub watch: bool,
    pub follow_symlinks: bool,
    pub enable_fs_root_scanning: bool,
    pub enable_home_dir_scanning: bool,
    pub git_recency: GitRecencyConfig,
}
```

- **FFF-0.11.0-API-007**: Public. `FuzzySearchOptions::default()` MUST combine derived zero/`None` fields with `PaginationArgs::default()` of offset 0 and limit 100. Deriving `Default` for `FuzzySearchOptions` does not invoke zero-as-automatic semantics except where documented for threads. (`src/file_picker.rs:81-93`; `src/types.rs:859-872`)
`FilePickerOptions::default()` MUST have these values:

| Option | Default | Option | Default |
|---|---|---|---|
| `base_path` | `"."` | `enable_mmap_cache` | false |
| `enable_content_indexing` | false | `mode` | Neovim |
| `cache_budget` | `None` | `watch` | true |
| `follow_symlinks` | false | `enable_fs_root_scanning` | false |
| `enable_home_dir_scanning` | false | `git_recency` | enabled, 10 commits, 50 files/commit |

(`src/file_picker.rs:546-587`; `src/git_recency.rs:12-21`)

- **FFF-0.11.0-API-008**: Public. The picker method family MUST include `new`, `new_with_shared_state`, `collect_files`, `fuzzy_search`, `fuzzy_search_directories`, `fuzzy_search_mixed`, `glob`, `grep` and `multi_grep` with the signatures at `src/file_picker.rs:874-1071,1079-1448`.
- **FFF-0.11.0-API-009**: Public. Picker inspection MUST expose base/git paths, configured flags, cache budget, file and directory slices, live file count, overflow files, scan progress, path lookup and frecency update methods as shown at `src/file_picker.rs:647-770,1450-1462,1600-1638`.
- **FFF-0.11.0-API-010**: Public. Incremental mutation MUST expose `handle_create_or_modify`, `add_new_file`, `remove_file_by_path`, `remove_all_files_in_dir`, `cancel`, `stop_background_monitor`, activity flags and the watcher-ready signal. (`src/file_picker.rs:1640-1951`)
- **FFF-0.11.0-API-011**: Public. File construction MUST expose `FileItem::new`, `new_raw`, `new_from_walk`, `new_from_walk_parts` and `new_from_walk_bytes` with their metadata and status inputs. (`src/types.rs:302-331`; `src/file_picker.rs:398-527`)
- **FFF-0.11.0-API-012**: Public. `FileItem` MUST expose public metadata fields `size`, `modified`, `access_frecency_score`, `modification_frecency_score`, `git_recency_score` and `git_status`; path reconstruction, flags and frecency helpers MUST follow `src/types.rs:247-262,333-635`.
- **FFF-0.11.0-API-013**: Public. `DirItem` MUST expose deletion/overflow checks, last-segment offset, atomic frecency operations, relative/absolute path and dirname accessors. (`src/types.rs:75-221`)
- **FFF-0.11.0-API-014**: Public. Result shapes MUST preserve parallel item and score vectors and totals for `SearchResult`, `DirSearchResult` and `MixedSearchResult`. Only `SearchResult` has the parallel highlight vector `match_byte_offsets`. Mixed items MUST be `File` or `Dir` variants. (`src/types.rs:897-939`)
- **FFF-0.11.0-API-015**: Public. `Score` MUST expose total, base, filename, special-filename, frecency, git-status, git-recency, distance, current-file, combo and path-alignment terms, plus `exact_match` and `match_type`. (`src/types.rs:842-857`)
- **FFF-0.11.0-API-016**: Public. Flag values MUST be file `BINARY=1`, `DELETED=2`, `OVERFLOW=4`, and directory `OVERFLOW=1`, `DELETED=2`. (`src/types.rs:56-73`)
- **FFF-0.11.0-API-017**: Public. `FFFStringStorage` MUST supply base, overflow and per-file arenas; `FileSliceExt::live_count` MUST count non-deleted items. (`src/types.rs:15-54`)

### 4.2 Shared state, database and watch signatures

- **FFF-0.11.0-API-018**: Public. `SharedFilePicker` MUST wrap optional picker state behind parking-lot read/write guards, and support cancel, three wait operations, async full rescan, rescan counters, watch lifecycle and git refresh methods at `src/shared.rs:119-435`.
- **FFF-0.11.0-API-019**: Public. `SharedFrecency` and `SharedQueryTracker` MUST be aliases of `SharedDb<T>`; `SharedDb` MUST provide `default`, `noop`, `read`, `write`, `init` and `destroy`. (`src/shared.rs:437-547`)
- **FFF-0.11.0-API-020**: Public. `WatchId` MUST be a transparent `u64`; `WatchOptions` MUST default to no extra ignores; event kinds MUST be Created=0, Modified=1, Removed=2, Rescan=3 and Renamed=4. (`src/watcher/watch.rs:10-60`)
- **FFF-0.11.0-API-021**: Public. `WatchEvent` MUST carry absolute `path`, `kind` and optional rename source `from`; `WatchEventKind::as_str` MUST return lowercase names. (`src/watcher/watch.rs:17-53`)
- **FFF-0.11.0-API-022**: Public. `DbHealthChecker` MUST expose environment access, health status, entry counts and a `get_health` summary containing path, real disk size, counts and health. (`src/dbs/db_healthcheck.rs:1-39`)
- **FFF-0.11.0-API-023**: Public. Public path helpers MUST cover canonicalisation, slash conversion, native slash rewriting, normalisation, non-Windows `~/` expansion and current-file distance penalties. (`src/path_utils.rs:1-131`)
- **FFF-0.11.0-API-024**: Public. Public git helpers MUST expose `is_modified_status`, `format_git_status_opt` and `format_git_status`; the status cache itself remains crate-private. An absent status is formatted as `clean`, not `unknown`. (`src/git.rs:47-49,149-193`)
- **FFF-0.11.0-API-025**: Public. Public logging helpers MUST include panic-hook installation, level parsing, trace ID/span generation and one-time tracing initialisation with rotation. (`src/log.rs:86-155,207-281`)

## 5. Query model and constraint grammar

### 5.1 Parsed representation

`FFFQuery` use in this package establishes `raw_query`, `constraints`, `fuzzy_query` and optional `location` fields. Fuzzy forms used are `Empty`, `Text` and `Parts`. Constraint forms handled are `Glob`, `Extension`, `PathSegment`, `FilePath`, `Text`, `GitStatus`, `Not`, `Parts`, `Exclude` and `FileType`. (`src/file_picker.rs:1375-1380`; `src/index/constraints.rs:311-356`; `src/types.rs:887-905`)

- **FFF-0.11.0-QUERY-001**: Public. File-search clients MUST parse with `QueryParser::default()` or the re-exported file-search configuration and pass the resulting borrowed query to search. (`src/lib.rs:73-91`; `tests/overflow_frecency_segfault.rs:83`)
- **FFF-0.11.0-QUERY-002**: Public. `parse_grep_query` MUST construct `QueryParser::new(GrepConfig)` and parse the supplied borrowed string. (`src/grep/grep.rs:491-494`)
- **FFF-0.11.0-QUERY-003**: Behaviour. The effective file-search query MUST be `Text`, otherwise the first `Parts` element even if it is empty, otherwise trimmed raw text. (`src/file_picker.rs:1105-1113`; `src/types.rs:887-895`)
- **FFF-0.11.0-QUERY-004**: Behaviour. Constraint-only and one-character fuzzy text MUST use frecency-only file scoring. `Text` requires at least two bytes for fuzzy matching. (`src/score.rs:620-626,911-970`)
- **FFF-0.11.0-QUERY-005**: Behaviour. Every constraint does not filter uniformly: bare Extension values OR together; all remaining constraints AND in parser order with short-circuit failure. Nested `Not` toggles negation recursively. (`src/index/constraints.rs:125-144,193-297,299-358`)
- **FFF-0.11.0-QUERY-006**: Behaviour. `Parts`, `Exclude` and `FileType` MUST evaluate to true in the constraint evaluator. Any effect their parser representation has elsewhere MUST NOT be mistaken for filtering at this layer. (`src/index/constraints.rs:354-356`)

### 5.2 Source-evidenced surface spellings

These are compatibility examples, not a replacement for the external parser grammar:

| Spelling family | Source-evidenced purpose |
|---|---|
| `name *.rs` | extension constraint with remaining text |
| `**/*.rs`, `src/**` | glob against relative path |
| `!test`, `!node_modules` | exclusion examples exercised by parser benchmarks |
| `src/`, `/src/` | path-segment examples |
| `git:modified`, `status:modified` | modified-status constraints |
| `type:rust` | file-type token, but no filtering in the evaluator |
| `scope/target.css …` under `AiGrepConfig` | file-path scope plus content text |

(`benches/parse_bench.rs:4-50,119-148`; `tests/path_separator_constraint_test.rs:82-97,157-187`; `src/score.rs:1728-1831`; `src/grep/grep_tests.rs:470-523`)

- **FFF-0.11.0-QUERY-007**: Behaviour. Extension matching MUST require a literal dot before an ASCII-case-insensitive suffix and must reject `.rs` itself and names no longer than the extension plus dot. (`src/index/constraints.rs:75-87`)
- **FFF-0.11.0-QUERY-008**: Behaviour. `PathSegment` MUST match a complete directory portion, including a multi-segment portion, at separator boundaries. It MUST NOT match a partial segment or a final filename without a following separator. `/` and `\` boundaries MUST both be accepted. (`src/index/constraints.rs:19-38,89-123,603-683`)
- **FFF-0.11.0-QUERY-009**: Behaviour. `FilePath` MUST match the entire relative path or a suffix beginning after a separator, ASCII-case-insensitively and with either separator accepted. UTF-8 boundaries MUST be preserved. (`src/index/constraints.rs:19-73,685-768`)
- **FFF-0.11.0-QUERY-010**: Behaviour. `Text` and negated text MUST use ASCII-case-insensitive substring search over the relative path. Non-ASCII case folding is not implied. (`src/index/constraints.rs:345-349`; `src/simd_string_utils/memmem.rs:301-366`)
- **FFF-0.11.0-QUERY-011**: Behaviour. Git status filters MUST implement modified, untracked, staged and unmodified as in `matches_git_status`; absent status counts only as unmodified. (`src/index/constraints.rs:360-376`)
- **FFF-0.11.0-QUERY-012**: Behaviour. Glob compilation MUST use `globset::Glob` in a ripgrep-only build, or zlob `RECOMMENDED|PERIOD` when zlob is enabled. Invalid or failed glob compilation MUST produce an all-false mask for that glob, not a panic. (`src/index/constraints.rs:146-167,511-556`)
- **FFF-0.11.0-QUERY-013**: Behaviour. Glob matching MUST target canonical relative paths and reach dot-directories. The `PERIOD` requirement applies specifically to zlob parity. (`src/index/constraints.rs:151-155,446-480`; `tests/dotdir_glob_constraint_test.rs:62-98`)
- **FFF-0.11.0-QUERY-014**: Behaviour. `FilePicker::glob(pattern, options)` MUST bypass token parsing, construct exactly one `Glob(pattern)` constraint with empty fuzzy text and no location, then use normal file search. (`src/file_picker.rs:1363-1387`)
- **FFF-0.11.0-QUERY-015**: Open. Exact token escaping, location syntax, parser precedence and mappings to `Exclude`/`Parts` MUST remain open in this document because they are defined by `fff-query-parser`, not this source package. Conformance tests for them MUST pin that dependency separately.

## 6. Traversal, path representation, symlinks and binary classification

### 6.1 Base path and walking

- **FFF-0.11.0-WALK-001**: Behaviour. Construction MUST reject a nonexistent base with `InvalidPath`, lexical-resolve relative bases against current directory without resolving symlinks, and refuse filesystem root or exact home directory unless their separate overrides are true. The home comparison is textual, so a home path through a symbolic link is not recognised. (`src/file_picker.rs:874-908`)
- **FFF-0.11.0-WALK-002**: Behaviour. Windows base canonicalisation MUST use `dunce` to avoid a `\\?\` prefix; non-Windows construction does not canonicalise the base. (`src/file_picker.rs:882-908`; `src/path_utils.rs:3-11`)
- **FFF-0.11.0-WALK-003**: Behaviour. Repository discovery MUST use `Repository::discover` and a non-bare workdir; `has_git_repo` changes hidden-file handling and ignore behaviour. (`src/file_picker.rs:2049-2061,2089-2103`)
- **FFF-0.11.0-WALK-004**: Behaviour. The default ripgrep walker MUST configure `hidden(!is_git_repo)`, git ignore, git exclude, global git ignore, `.ignore`, caller-selected link following and the background worker count. (`src/walk/ripgrep.rs:13-35`)
- **FFF-0.11.0-WALK-005**: Behaviour. Walk entries MUST include actual files, plus every visited non-root directory with a trailing `/`, including empty and pure-ancestor directories. The directory table MUST also hold an entry with an empty path if a file lies directly in the root. Walker errors MUST be skipped entry-by-entry in the ripgrep backend. (`src/walk/ripgrep.rs:37-86`; `src/file_picker.rs:2243-2327`)
- **FFF-0.11.0-WALK-006**: Behaviour. Any path with a `.git` component MUST be excluded from indexed content, while selected git metadata may still be watched for status changes. (`src/walk/ripgrep.rs:51-75`; `src/watcher/background_watcher.rs:291-295,956-961`)
- **FFF-0.11.0-WALK-007**: Behaviour. Non-git walking MUST exclude hidden entries and add the non-code override list in `src/ignore.rs:5-65`. The exact list is:

```text
all systems:
  node_modules, __pycache__, venv, .venv,
  target/debug, target/release, target/rust-analyzer, target/criterion,
  go/pkg/mod, .cargo/registry, .rustup/toolchains, .gradle/caches,
  .m2/repository, .npm/_cacache, .pub-cache
all systems except Windows:
  .local/state
macOS, each below Library/:
  Application Support, Caches, Containers, Group Containers, pnpm, Metadata,
  Developer/CoreSimulator, Android, Logs, Daemon Containers, Trial,
  Preferences, Messages, IdentityServices
Windows:
  bin/Debug, bin/Release, Program Files, Program Files (x86),
  AppData/Local, AppData/Roaming
```

An entry applies at every depth below the root. Commas separate the entries; an entry can hold a space.
- **FFF-0.11.0-WALK-008**: Internal. Zlob MUST be selected whenever its feature is enabled, even if ripgrep is also enabled. It uses `GITIGNORE`, optional `SKIP_HIDDEN`, optional `FOLLOW_SYMLINKS`, bulk size/mtime and the same extra-ignore list. (`src/walk/mod.rs:11-19`; `src/walk/zlob.rs:13-47`)
- **FFF-0.11.0-WALK-009**: Defect. A zlob walk failure MUST return `WalkFailed`. Despite its comment about preserving a partial index, the function returns `Err` without `WalkOutput`, so the caller receives no partial pairs. (`src/walk/zlob.rs:98-105`; `src/scan.rs:167-181`)
- **FFF-0.11.0-WALK-010**: Behaviour. Default indexing MUST NOT follow symbolic links. `follow_symlinks=true` affects walking, but watcher notify configuration remains `with_follow_symlinks(false)`. (`src/file_picker.rs:572-585`; `src/walk/ripgrep.rs:20-29`; `src/watcher/background_watcher.rs:185-189`)
- **FFF-0.11.0-WALK-011**: Behaviour. Relative paths MUST be lossy UTF-8 and `/`-canonical; Windows absolute-path reconstruction MUST nativise separators. Non-UTF-8 original bytes are therefore not round-trippable. (`src/file_picker.rs:413-440,470-527`; `src/path_utils.rs:13-61`)
- **FFF-0.11.0-WALK-012**: Behaviour. Scan files MUST sort by parent directory and filename, then partition indexable entries before non-indexable entries using non-binary, size greater than zero and size at most 2 MiB. Overflow entries remain outside those base partitions. (`src/file_picker.rs:96-125,2105-2169`)
- **FFF-0.11.0-WALK-013**: Behaviour. The progress counter MUST count collected files; the ripgrep backend increments once per accepted file and zlob stores progress every 13 files plus the exact final count. (`src/walk/ripgrep.rs:60-65`; `src/walk/zlob.rs:87-109`)

### 6.2 Binary and encoding rules

- **FFF-0.11.0-WALK-014**: Behaviour. Initial triage MUST mark the case-sensitive extension list in `is_binary_extension_str` as binary before content reads. The list is enumerated at `src/file_picker.rs:2329-2404`; an implementation MUST use that exact release list for strict parity.

The exact default binary set is:

```text
7z a aac ai apk appimage arrow astc
avi avif bcmap bin blend blp bmp bz2
cab class cmi cmt cmti cmx cpio cr2
crx cur db db-shm db-wal dds deb dex
dia dll dmg dng doc docx dylib egg
elf eot exe exr flac flatpak flv ggml
gguf gif glb gz h5 hdf5 hdr heic
heif icns ico iso j2k jar joblib jp2
jpeg jpg jsonlz4 jxl ktx ktx2 ldb lib
lz4 lzma m4a mdb mhtml mkv mov mp3
mp4 mpeg mpg msi nef nib npy npz
nupkg o ogg onnx opus otf pak parquet
pb pcm pdf png ppt pptx psd pt
pvr pyc pyo rar reapeaks rgbe rpm safetensors
so sqlite sqlite-shm sqlite-wal sqlite3 sqlite3-shm sqlite3-wal suo
swiftdeps swiftdeps~ swiftdoc swiftmodule swiftsourceinfo tar tflite tfrecord
tga tif tiff ttf war wasm wav webarchive
webm webp whl wma wmv woff woff2 xls
xlsx xz zip zst
```

For strict 0.11.0 conformance the set contains 148 distinct case-sensitive
suffixes in the sorted order shown above. The list is checked directly against
`src/file_picker.rs::is_binary_extension_str` by
`python3 scripts/check_search_stack_specs.py --fff-source <package-dir>`.
- **FFF-0.11.0-WALK-015**: Behaviour. Content binary detection MUST mean “at least one NUL byte in the scanned bytes”. It is not UTF-8 validation or a MIME classifier. (`src/types.rs:290-300`)
- **FFF-0.11.0-WALK-016**: Behaviour. Incremental create/modify classification MUST use 16 KiB chunks and continue to end of file when invoked. Once binary, modification handling does not reclassify back to text by this route. (`src/types.rs:570-600`; `src/file_picker.rs:1688-1695,1736-1745`)
- **FFF-0.11.0-WALK-017**: Behaviour. Post-scan sniffing MUST cover greppable files no larger than 10 MiB. Bigram building reads at most 2 MiB per indexable file and sets binary status from any NUL in those bytes. Files over the 10 MiB grep cap need no content classification for grep eligibility. (`src/index/bigram_filter.rs:1061-1078,1108-1138,1160-1187`; `src/constants.rs:1-9`)
- **FFF-0.11.0-WALK-018**: Behaviour. Grep prefilter MUST exclude deleted, binary, empty and over-`max_file_size` entries before reading. (`src/grep/prefilter.rs:62-79,152-166`)
- **FFF-0.11.0-WALK-019**: Behaviour. Plain, regex and multi-pattern results MUST decode displayed lines with `String::from_utf8_lossy`; fuzzy matching MUST skip individual lines that are not valid UTF-8. Matching still occurs against original bytes in non-fuzzy modes. (`src/grep/grep.rs:133-177`; `src/grep/sink.rs:48-65`; `src/grep/fuzzy_grep.rs:192-225`)
- **FFF-0.11.0-WALK-020**: Internal. Invalid UTF-8 paths are lossy-converted, and zlob MUST recalculate a byte basename offset when the raw directory prefix was invalid so it cannot split U+FFFD. (`src/file_picker.rs:503-527`; `src/walk/zlob.rs:79-85`)

## 7. Index representation and candidate generation

- **FFF-0.11.0-INDEX-001**: Internal. Base paths SHOULD use a deduplicated arena of aligned 16-byte chunks and per-path `u32` chunk indices. Path byte lengths and filename offsets are stored as `u16`. Alternative storage is conformant if public paths and match inputs are identical. (`src/simd_path.rs:4-18,72-124,280-369`)
- **FFF-0.11.0-INDEX-002**: Behaviour. A path arena sized with `PATH_BUF_SIZE` MUST be 4096 on Windows and `libc::PATH_MAX` elsewhere; path pointer buffers MUST cover all 16-byte chunks in that bound. (`src/constants.rs:43-48`; `src/simd_path.rs:70-73,118-125`)
- **FFF-0.11.0-INDEX-003**: Behaviour. Deletion MUST preserve slots as tombstones so base/bigram indices remain valid. Additions MUST use overflow storage and return failure once insertion capacity is rejected so the watcher can request rescan. (`src/types.rs:56-66,602-633`; `src/file_picker.rs:1640-1775`)
- **FFF-0.11.0-INDEX-004**: Behaviour. Content indexing MUST be built only after the base list is committed. Files become searchable before that optional post-scan finishes; completion requires both `scanning=false` and no live post-scan snapshot. (`src/scan.rs:184-240`; `src/shared.rs:185-203`)
- **FFF-0.11.0-INDEX-005**: Behaviour. Bigram construction MUST normalise printable ASCII 32..=126 to lowercase, ignore other bytes as pair members, and index both adjacent and distance-two pairs. (`src/index/bigram_filter.rs:179-230,833-968,1080-1158`)
- **FFF-0.11.0-INDEX-006**: Internal. Bigram storage MUST cap columns at 5000 and degrade to no prefilter if its anonymous slab cannot be allocated. Correctness MUST NOT depend on successful index allocation. (`src/index/bigram_filter.rs:12-22,58-138`; `src/index/column_slab.rs:29-64`)
- **FFF-0.11.0-INDEX-007**: Behaviour. Compression MUST retain adjacent columns meeting the density rule and below 90% population, with sparse gap encoding when smaller; the skip-1 minimum density is 12%. Missing query columns MUST be ignored for AND, while any unusable OR branch disables that candidate filter. (`src/index/bigram_filter.rs:371-504,1044-1050`; `src/index/bigram_query.rs:91-134`)
- **FFF-0.11.0-INDEX-008**: Behaviour. Literal candidate sets MUST AND available adjacent/skip bigrams within one pattern and OR candidate bitsets across patterns. Non-indexable base entries and overflow entries MUST always be content-scanned, subject to normal eligibility and constraints. (`src/index/candidates.rs:29-65`; `src/index/bigram_filter.rs:605-669`; `src/grep/prefilter.rs:82-166`)
- **FFF-0.11.0-INDEX-009**: Behaviour. Regex candidate generation MUST conservatively parse HIR with Unicode and UTF-8 modes disabled, supporting mandatory literal/conjunction, alternation, classes up to 16 expanded bytes, and distance-two links across one-byte wildcards. `Any` or unusable branches MUST disable prefiltering. (`src/index/bigram_query.rs:57-68,247-452,454-543,618-650`)
- **FFF-0.11.0-INDEX-010**: Behaviour. Fuzzy candidates MUST use at most seven evenly spaced probe bigrams. With `max_typos=min(len/3,2)`, it MUST require `n-max_typos` probes via an OR of AND subsets; too few probes degrade to OR and no bigrams degrade to `Any`. Each typo can change two neighbouring bigrams, but the count allows for only one, so this filter can drop a file that the matcher would accept (section 21). (`src/index/candidates.rs:4-6,87-103`; `src/index/bigram_query.rs:155-245`)
- **FFF-0.11.0-INDEX-011**: Behaviour. Watchers MUST maintain a base overlay with tombstones and per-modified-file bigrams. Literal queries recheck modified bigrams; regex and fuzzy candidate generation conservatively includes every modified file. (`src/index/candidates.rs:15-27,54-64,110-118`; `src/index/bigram_filter.rs:970-1042`; `src/file_picker.rs:1697-1709,1777-1795`)
- **FFF-0.11.0-INDEX-012**: Behaviour. Candidate filtering MUST be an optimisation only except where explicitly recorded as a defect. Final content match results MUST NOT require only a bigram when the corresponding filter is unavailable. (`src/grep/grep.rs:361-377`; `src/index/bigram_query.rs:91-134`)
- **FFF-0.11.0-INDEX-013**: Defect. In multi-pattern literal candidates, patterns yielding no usable query are skipped rather than disabling the combined filter. If another pattern does yield candidates, a one-character or otherwise unindexed alternative can be omitted incorrectly. Strict tests SHOULD expose this at `src/index/candidates.rs:32-65`; repaired implementations MUST return no candidate filter in this situation.

## 8. Fuzzy matching and typo rules

- **FFF-0.11.0-FUZZY-001**: Behaviour. File and directory matching MUST pass resolved relative-path chunks to `neo_frizbee`, with unsorted results and caller/effective thread count. Deleted files MUST resolve to no candidate; directory search additionally removes deleted directories before matching. (`src/score.rs:38-131,289-383,388-452`)
- **FFF-0.11.0-FUZZY-002**: Behaviour. File-search typo budget MUST be `(effective_query.len() as u16 / 4).clamp(2,6)`, where length is UTF-8 bytes. Subsequent query parts cap their budget at that part's byte length. (`src/file_picker.rs:1105-1114`; `src/score.rs:88-93`)
- **FFF-0.11.0-FUZZY-003**: Behaviour. Parts shorter than two bytes MUST be removed before matching. Every remaining part MUST match the same path, narrowing survivors in order. (`src/score.rs:54-131,306-383`)
- **FFF-0.11.0-FUZZY-004**: Behaviour. Uppercase in any fuzzy part MUST set neo_frizbee `capitalization_bonus=8` and `matching_case_bonus=4`; otherwise those fields are zero while other scoring defaults remain. (`src/score.rs:430-443,628-647`)
- **FFF-0.11.0-FUZZY-005**: Behaviour. A path-like query containing `/` or the platform separator MUST disable filename fallback matching and enable path-alignment scoring. Path-only fallback also MUST be skipped when there are more than 15,000 path matches. (`src/score.rs:628-697,814-841`)
- **FFF-0.11.0-FUZZY-006**: Behaviour. Filename fallback MUST run the first fuzzy part on basenames for path matches estimated to start before the basename. This repairs classification, not the base path score. (`src/score.rs:660-697,731-775`)
- **FFF-0.11.0-FUZZY-007**: Behaviour. Search highlights MUST rerun each retained part on paginated path strings, convert character indices to UTF-8 byte ranges, and merge touching or overlapping ranges in ascending order. One part has the global typo budget; later parts use the per-part cap. (`src/score.rs:165-287`)
- **FFF-0.11.0-FUZZY-008**: Behaviour. An empty or too-short fuzzy representation MUST return one empty highlight vector per returned item. (`src/score.rs:172-180`)
- **FFF-0.11.0-FUZZY-009**: Defect. Multi-part base score combination divides by total part count at every narrowing round instead of computing one final arithmetic mean. For three parts, the recurrence produces `(s0+s1+3*s2)/9`. Strict compatibility MUST follow `src/score.rs:88-127`; portable tests MUST lock this observed behaviour separately from the comment claiming an average.
- **FFF-0.11.0-FUZZY-010**: Defect. A non-empty `Parts` list whose elements are all shorter than two bytes yields no file fuzzy matches, whereas directory matching falls back to frecency. (`src/score.rs:61-70,412-428,620-626`)
- **FFF-0.11.0-FUZZY-011**: Open. Primitive alignment, edit/typo costs and the initial `u16` base score MUST be obtained from `neo_frizbee` 0.13.3 for full independent equivalence. This package supplies configuration and composite arithmetic, not frizbee's internal formula. (`Cargo.toml:243-245`; `src/score.rs:638-647`)

## 9. Exact composite scoring, sorting and pagination

### 9.1 File fuzzy score

Let `B` be the `u16` fuzzy base converted to `i32`, `A=access_frecency_score`, `M=modification_frecency_score`, `R=git_recency_score`. All additions to total use `i32::saturating_add`. (`src/score.rs:704-883`)

- **FFF-0.11.0-SCORE-001**: Behaviour. Fuzzy frecency MUST be `F=(B*(A+M))/100`, using saturating multiplication followed by truncating integer division. (`src/score.rs:711-713`; `src/types.rs:448-451`)
- **FFF-0.11.0-SCORE-002**: Behaviour. Modified git status MUST add `G=B*15/100`. Modified status is precisely worktree/index modified, worktree/index new or worktree renamed. (`src/score.rs:714-719`; `src/git.rs:149-158`)
- **FFF-0.11.0-SCORE-003**: Behaviour. Git recency MUST add `R` directly, with one point per qualifying changed-file participation rather than a time decay. (`src/score.rs:719,843-851`; `src/git_recency.rs:94-125`)
- **FFF-0.11.0-SCORE-004**: Behaviour. Distance MUST be negative `min(depth_from_common,20)` where depth counts current-file directory components after the common prefix. It considers only the current-file directory depth, not the candidate's excess depth. (`src/path_utils.rs:79-131`; `src/score.rs:721-729`)
- **FFF-0.11.0-SCORE-005**: Behaviour. A current-file exact relative-path match MUST subtract `B/4` in fuzzy mode. (`src/score.rs:790-791,972-988`)
- **FFF-0.11.0-SCORE-006**: Behaviour. Exact filename detection MUST accept a frizbee exact fallback or an in-filename path match whose first-part byte length equals the basename length and compares ASCII-case-insensitively. (`src/score.rs:731-757`)
- **FFF-0.11.0-SCORE-007**: Behaviour. Exact filename bonus MUST be `(B/5)*2`. Fuzzy filename bonus MUST be `min(B/6,30)`, scaled by `min(fallback_score,first_part_len*16)/(first_part_len*16)` only for fallback matches. Directory-only matches receive no filename bonus. (`src/score.rs:759-775`)
- **FFF-0.11.0-SCORE-008**: Behaviour. When there is no filename match and basename length is 5..=11 bytes, listed entry-point names MUST receive `B*5/100`. The exact list is at `src/score.rs:888-909`; the same amount MUST appear in `special_filename_bonus` and the combined `filename_bonus` field.
- **FFF-0.11.0-SCORE-009**: Behaviour. Combo matching MUST compare the recorded path suffix to the candidate relative path. If `min_combo_count=0`, a matching entry adds 1000; otherwise if its count meets the threshold it adds `open_count*multiplier`, and below the threshold it adds 0. The scoring code has a branch that adds `open_count*5` below the threshold, but the public search cannot reach it: `QueryTracker::get_last_query_entry` returns no entry below the same threshold. The products are plain `i32` arithmetic without an overflow check (section 21). (`src/score.rs:792-812`; `src/file_picker.rs:1115-1126`; `src/dbs/query_tracker.rs:331-355`)
- **FFF-0.11.0-SCORE-010**: Behaviour. Path alignment MUST compute case-insensitive ASCII common suffix length. If it exceeds 10 and covers at least 30% of first-part bytes, add `B*coverage/100`, where coverage is integer percentage. (`src/score.rs:814-841`)
- **FFF-0.11.0-SCORE-011**: Behaviour. Fuzzy total MUST be `B+F+G+R+distance+filename_bonus+current_file_penalty+combo+path_alignment`, with saturating additions. The combo term is computed before these additions and does not saturate (SCORE-009). `match_type` priority MUST be exact filename, fuzzy filename, exact path, fuzzy path. (`src/score.rs:843-879`)

### 9.2 Empty-fuzzy, directory and mixed scoring

- **FFF-0.11.0-SCORE-012**: Behaviour. Empty-fuzzy file scoring MUST set `F0=A+4*M`, modified-status boost to `F0*15/100`, subtract `F0` for the current file, and add git recency. It MUST NOT apply distance, filename or combo terms. (`src/score.rs:911-970`)
- **FFF-0.11.0-SCORE-013**: Behaviour. Empty-fuzzy directory scoring MUST set total and frecency boost to the directory's maximum direct-child access frecency and use match type `frecency`. (`src/score.rs:535-554`; `src/types.rs:151-167`)
- **FFF-0.11.0-SCORE-014**: Behaviour. Fuzzy directory frecency MUST be `B*max_access_frecency/100`; exact dirname bonus is `(B/5)*2`, fuzzy dirname bonus is `B/6`, and distance uses the same current-file rule. The compared dirname keeps its final `/`, so the query `targetdir/` can get the exact bonus and the query `targetdir` cannot. Git, current-file, combo and alignment terms remain zero. (`src/score.rs:385-533`)
- **FFF-0.11.0-SCORE-015**: Behaviour. Mixed search with raw query ending in `/` or native separator MUST search only directories. Otherwise it searches both, merges by descending total with an unstable total-only sort and paginates after merging. (`src/file_picker.rs:1237-1360`)
- **FFF-0.11.0-SCORE-016**: Defect. Mixed search maps `pagination.limit=0` to 100, while file and directory searches map zero to all matches. Mixed internal candidate limits are `2*(offset+limit)` with saturation. (`src/file_picker.rs:1252-1273,1310-1317`; `src/score.rs:1004-1009`)

### 9.3 Ordering and pages

- **FFF-0.11.0-SCORE-017**: Behaviour. File results MUST order by total descending, then `modified` descending. No path tie-break is specified after equal total and equal mtime. (`src/score.rs:990-1055`)
- **FFF-0.11.0-SCORE-018**: Internal. Overflow matches MUST be presented to sorting before base matches. Because final sorting is not a documented total path tie-break, callers MUST NOT infer a universal path order from this optimisation. (`src/score.rs:133-163`; `src/sort_buffer.rs:43-67`)
- **FFF-0.11.0-SCORE-019**: Behaviour. Directory-only results MUST order by total descending without an mtime tie-break. Mixed results likewise specify only total descending. (`src/score.rs:556-596`; `src/file_picker.rs:1334-1336`)
- **FFF-0.11.0-SCORE-020**: Behaviour. File and directory `limit=0` MUST mean all matches; offset beyond or equal to total MUST return empty items and scores while retaining total matched. Otherwise page length MUST be at most limit. (`src/score.rs:556-596,994-1055`)
- **FFF-0.11.0-SCORE-021**: Behaviour. Totals MUST count matches before pagination, and `total_files`/`total_dirs` MUST be live index counts rather than candidate count. (`src/file_picker.rs:1102-1103,1165-1172,1192-1234`; `src/score.rs:998-1020`)
- **FFF-0.11.0-SCORE-022**: Behaviour. `PaginationArgs::default()` MUST be offset 0 and limit 100. (`src/types.rs:859-872`)
- **FFF-0.11.0-SCORE-023**: Defect. File and directory pagination drains the offset only when `results.len() > limit`. If `0 < offset < total` and `limit >= total`, the offset is ignored and all matches are returned. Strict tests MUST cover this branch at `src/score.rs:587-592,1044-1051`; a repaired implementation SHOULD always apply offset explicitly.

## 10. Frecency and query history

### 10.1 Access and modification scores

- **FFF-0.11.0-DB-001**: Public. `FrecencyTracker` MUST provide `open`, deprecated `new`, `db_path`, `seconds_since_last_access`, `access_count`, `track_access`, `copy_history`, `get_access_score` and `get_modification_score` with signatures at `src/dbs/frecency.rs:99-120,245-462`.
- **FFF-0.11.0-DB-002**: Behaviour. Frecency keys MUST be BLAKE3 of the UTF-8 absolute path string, after Windows canonicalisation when possible. Non-UTF-8 paths MUST return `InvalidPath`. (`src/dbs/frecency.rs:227-243`)
- **FFF-0.11.0-DB-003**: Behaviour. Each access MUST append current Unix seconds, remove timestamps older than 30 days and cap retained history at 128 by dropping from the front before append. (`src/dbs/frecency.rs:12-19,258-275`)
- **FFF-0.11.0-DB-004**: Behaviour. Neovim access decay MUST use `exp(-0.0693*days)` over 30 days; AI MUST use `exp(-0.231*days)` over seven days. Sum recent values newest-first, stopping at the first expired timestamp. (`src/dbs/frecency.rs:373-408`)
- **FFF-0.11.0-DB-005**: Behaviour. If the sum is at most 10, use it directly. Otherwise use `10+sqrt(sum-10)` and round to `i64`. (`src/dbs/frecency.rs:410-417`)
- **FFF-0.11.0-DB-006**: Behaviour. Modification score MUST be zero unless `is_modified_status` is true. Neovim thresholds are `(16,2m),(8,15m),(4,1h),(2,1d),(1,7d)`; AI thresholds are `(16,30s),(8,5m),(4,15m),(2,1h),(1,4h)`. (`src/dbs/frecency.rs:28-43,419-462`)
- **FFF-0.11.0-DB-007**: Behaviour. Between modification thresholds, score MUST use integer interpolation `previous_points-(point_difference*elapsed_since_previous)/(threshold_difference)`. Exact threshold equality returns that threshold's points. Future mtimes saturate elapsed to zero. (`src/dbs/frecency.rs:437-461`)
- **FFF-0.11.0-DB-008**: Behaviour. AI watcher changes MUST automatically track access only after at least 300 seconds since last tracked access, updating in-memory scores afterwards. Neovim watcher changes MUST NOT auto-track through that branch. (`src/watcher/background_watcher.rs:39-43,724-766`)
- **FFF-0.11.0-DB-009**: Behaviour. Rename history MUST be copied, not moved. Identical source/target or missing/empty source does nothing; an existing identical target does nothing; destination content otherwise becomes the complete source history. (`src/dbs/frecency.rs:318-371`; `src/watcher/background_watcher.rs:689-721`)
- **FFF-0.11.0-DB-010**: Behaviour. Background frecency GC MUST prune timestamp prefixes older than 30 days and delete wholly stale rows. It runs once per pooled environment after shared-store initialisation. (`src/dbs/frecency.rs:71-97,122-193`; `src/dbs/lmdb.rs:67-109`)

### 10.2 Query associations and history

- **FFF-0.11.0-DB-011**: Public. `QueryTracker` MUST expose open/new/db path, query completion, last entry/path, file history and grep history methods at `src/dbs/query_tracker.rs:105-135,228-462`; `QueryMatchEntry` exposes path, `open_count` and `last_opened`.
- **FFF-0.11.0-DB-012**: Behaviour. Project keys MUST be BLAKE3 of UTF-8 project path. Query association keys MUST be BLAKE3 of project bytes, literal `::`, then raw query bytes. (`src/dbs/query_tracker.rs:137-163`)
- **FFF-0.11.0-DB-013**: Behaviour. Completing the same query and file MUST increment count and update time; selecting another file MUST replace it with count 1. The association is one slot per project/query, not per-file history. (`src/dbs/query_tracker.rs:228-329`)
- **FFF-0.11.0-DB-014**: Behaviour. `get_last_query_entry` MUST return an association only when its count meets the supplied minimum. `get_last_query_path` separately returns the supplied boost only for exact path equality and count at least two. (`src/dbs/query_tracker.rs:331-391`)
- **FFF-0.11.0-DB-015**: Behaviour. Completion MUST append raw query text to file history; `track_grep_query` MUST append to a separate grep history. Each project history MUST retain the last 128 entries, duplicates included, with offset zero meaning newest. (`src/dbs/query_tracker.rs:12-38,165-225,393-462`)
- **FFF-0.11.0-DB-016**: Behaviour. Fuzzy search MUST look up the association only when both query tracker and project path are supplied, and failures to read it MUST be suppressed to no combo match. (`src/file_picker.rs:1114-1127`)
- **FFF-0.11.0-DB-017**: Behaviour. `SharedDb::noop()` MUST discard initialisation and provides no tracker. Normal `init` MUST replace the optional tracker and spawn GC; `destroy` MUST remove the database directory only after dropping the tracker and waiting at most five seconds for environment close. (`src/shared.rs:437-540`)

## 11. Grep interface and result contract

### 11.1 Options and output fields

`GrepSearchOptions` defaults are normative:

| Field | Default | Field | Default |
|---|---:|---|---:|
| `max_file_size` | 10 MiB | `max_matches_per_file` | 200 |
| `smart_case` | true | `casing` | `None` |
| `file_offset` | 0 | `page_limit` | 50 |
| `mode` | PlainText | `time_budget_ms` | 0 |
| `enforce_time_budget` | false | `before_context` | 0 |
| `after_context` | 0 | `classify_definitions` | false |
| `trim_whitespace` | false | `abort_signal` | `None` |

(`src/grep/types.rs:100-171`)

- **FFF-0.11.0-GREP-001**: Public. Modes MUST be PlainText, Regex and Fuzzy; casing MUST be Smart, Sensitive or Insensitive. Smart is insensitive exactly when the pattern contains no Unicode-uppercase character. (`src/grep/types.rs:8-41`)
- **FFF-0.11.0-GREP-002**: Public. Explicit `casing` MUST override legacy `smart_case`; otherwise true maps to Smart and false to Sensitive. (`src/grep/types.rs:142-149`)
- **FFF-0.11.0-GREP-003**: Public. `GrepMatch` MUST retain file index, one-based line, zero-based byte column, matched-line absolute byte offset, display line, byte spans, optional fuzzy score, definition flag and context vectors. (`src/grep/types.rs:43-69`)
- **FFF-0.11.0-GREP-004**: Public. `GrepResult` MUST retain deduplicated file references and the counters, resume cursor, regex fallback error and literal-fallback flag at `src/grep/types.rs:173-197`. Every match's `file_index` MUST index that result's own `files` vector.
- **FFF-0.11.0-GREP-005**: Behaviour. Empty effective text MUST return no matches. For single-pattern grep, non-empty fuzzy text uses `query.grep_text()`; constraint-only/empty representation uses trimmed raw text with the documented leading-backslash escape probe. (`src/grep/grep.rs:282-292,496-514`)
- **FFF-0.11.0-GREP-006**: Behaviour. Candidate files MUST order by `access+modification` frecency descending, then mtime descending, before applying `file_offset`. This order is not global path order. (`src/grep/prefilter.rs:169-185`)

### 11.2 Literal, multiline and regex modes

- **FFF-0.11.0-GREP-007**: Behaviour. PlainText MUST use literal byte substring search, not regular-expression interpretation. Case-insensitive literal matching is ASCII-only, with non-overlapping line dispatch but overlapping-by-one highlight occurrence scanning. (`src/grep/grep.rs:22-111`; `src/simd_string_utils/memmem.rs:301-356`)
- **FFF-0.11.0-GREP-008**: Behaviour. Each matched line MUST be emitted at most once per matcher invocation, with all visible literal/regex/multi-pattern occurrences highlighted in that line. Per-file match limits count matched lines, not occurrences. (`src/grep/grep.rs:120-179`; `src/grep/regex.rs:65-126`; `src/grep/multi_pattern.rs:40-92`)
- **FFF-0.11.0-GREP-009**: Behaviour. Odd-backslash `\n` escape sequences MUST become real newlines for plain matching; an even-backslash sequence remains literal. Plain multiline matching MUST enable the searcher's multiline mode and supply one automatic after-context line per inserted newline when `after_context=0`. (`src/grep/grep.rs:339-359,451-489`)
- **FFF-0.11.0-GREP-010**: Behaviour. Regex MUST use `regex::bytes::RegexBuilder` with selected casing, `multi_line(true)` and `unicode(false)`. Every literal `\n` substring is replaced by a newline before compilation. (`src/grep/regex.rs:13-32`)
- **FFF-0.11.0-GREP-011**: Behaviour. Invalid regex MUST fall back to literal matching and set `regex_fallback_error`; successful regex MUST leave it `None`. This is not a `Result` error. (`src/grep/grep.rs:296-337,420-448`; `src/grep/types.rs:190-193`)
- **FFF-0.11.0-GREP-012**: Behaviour. Multiline regex output MUST keep the first line in `line_content`, move remaining blob lines into after-context and highlight only spans visible in the first line. (`src/grep/regex.rs:78-121`; `src/grep/sink.rs:177-190`)
- **FFF-0.11.0-GREP-013**: Behaviour. Display lines and context MUST be truncated to at most 512 UTF-8 bytes at a character boundary, with trailing CR/LF removed. Byte offsets MUST refer to the original untrimmed line unless whitespace trimming is requested. (`src/grep/sink.rs:5-7,30-65,94-175`)
- **FFF-0.11.0-GREP-014**: Behaviour. Before-context MUST be returned nearest order after reversal; after-context follows file order. Both are independent per match and may duplicate context across nearby matches. (`src/grep/sink.rs:94-160`)
- **FFF-0.11.0-GREP-015**: Behaviour. `trim_whitespace` MUST remove leading Unicode whitespace from the matched and context lines, saturating-subtracting the matched column and spans. It does not re-centre a match beyond the 512-byte truncation. (`src/grep/types.rs:71-98`; `src/grep/types.rs:246-251`)
- **FFF-0.11.0-GREP-016**: Behaviour. `has_regex_metacharacters(text)` MUST be exactly `regex::escape(text) != text`. (`src/grep/regex.rs:9-11`)

### 11.3 Fuzzy content mode

- **FFF-0.11.0-GREP-017**: Behaviour. Fuzzy typo budget MUST be `min(pattern_byte_length/3,2)`: zero for lengths 1–2, one for 3–5 and two thereafter. Matcher scoring MUST set exact-match bonus 100, prefix bonus zero, capitalization bonus zero for insensitive matching and four otherwise. (`src/grep/fuzzy_grep.rs:28-60`)
- **FFF-0.11.0-GREP-018**: Behaviour. A fuzzy line MUST score at least `8*pattern_byte_length`, which is 50% of the code's `16*length` perfect score. Its fuzzy score MUST be retained in `GrepMatch.fuzzy_score`; other modes use `None`. (`src/grep/fuzzy_grep.rs:62-66,309-323`; `src/grep/sink.rs:69-91`)
- **FFF-0.11.0-GREP-019**: Behaviour. Fuzzy acceptance MUST also require at least `max(length-typos,1)` matched characters, span at most `3*length`, at least 45% density for full-character subsequences or 65% with typos, and at most `max(length/3,2)` index discontinuities. (`src/grep/fuzzy_grep.rs:260-299`)
- **FFF-0.11.0-GREP-020**: Behaviour. File-level fuzzy prefilter MUST require at least `distinct_lowercased_ASCII_needle_count-typos` distinct case variants present, and skip non-UTF-8 lines. Fuzzy mode applies its time budget regardless of `enforce_time_budget`. (`src/grep/fuzzy_grep.rs:79-103,156-225`)
- **FFF-0.11.0-GREP-021**: Defect. Fuzzy context vectors are always empty; `before_context` and `after_context` are not passed into fuzzy `GrepMatch` construction. Tests MUST NOT infer context support shared with literal/regex. (`src/grep/fuzzy_grep.rs:309-323`)

### 11.4 Multi-pattern search

- **FFF-0.11.0-GREP-022**: Behaviour. `multi_grep(patterns,constraints,options)` MUST perform literal OR search with one Aho–Corasick automaton and no memmem whole-file prefilter. `options.mode` does not select another multi-pattern algorithm. (`src/file_picker.rs:1418-1448`; `src/grep/multi_pattern.rs:94-187`)
- **FFF-0.11.0-GREP-023**: Behaviour. Multi-pattern insensitive matching MUST be enabled only if every pattern is insensitive under effective casing, using ASCII case-insensitive Aho–Corasick. (`src/grep/multi_pattern.rs:139-145`)
- **FFF-0.11.0-GREP-024**: Behaviour. Empty pattern list or all-empty patterns MUST return empty. Multi-pattern MUST NOT apply single-grep FilePath retry or raw-literal fallback; zero candidates remain no matches. (`src/grep/multi_pattern.rs:115-137`; `src/grep/prefilter.rs:8-48`)
- **FFF-0.11.0-GREP-025**: Open. A mixture of empty and non-empty patterns is not rejected before automaton construction. Its empty-pattern matching behaviour is delegated to Aho–Corasick and SHOULD be pinned by a downstream conformance probe rather than inferred. (`src/grep/multi_pattern.rs:115-145`)

### 11.5 Limits, fallback, time and ordering

- **FFF-0.11.0-GREP-026**: Behaviour. `max_matches_per_file=0` MUST mean unlimited matched lines. `page_limit` is a soft cap: a file that reaches or crosses it is emitted in full, subject to its per-file cap. (`src/grep/grep.rs:123-131`; `src/grep/types.rs:246-260`; `src/grep/grep.rs:655-679`)
- **FFF-0.11.0-GREP-027**: Behaviour. `next_file_offset=0` MUST mean exhausted. Otherwise it MUST be the supplied file offset plus consumed eligible files; the next call slices after `file_offset`. A zero-match complete scan MUST be exhausted. (`src/grep/types.rs:262-288`; `src/grep/grep.rs:686-709`; `src/grep/prefilter.rs:177-184`)
- **FFF-0.11.0-GREP-028**: Behaviour. Aborting skips the lowest unsearched candidate index and resumes there. Already parallel-produced results at or above that index MUST be discarded. File zero is never skipped, allowing forward progress. Plain and regex search read the abort signal and the clock only at every eighth candidate of a chunk, so a search of a few files can complete after an abort. (`src/grep/grep.rs:559-619,650-697`)
- **FFF-0.11.0-GREP-029**: Behaviour. Plain and regex time budget MUST be disabled at zero. Without `enforce_time_budget`, it activates only once accumulated matches exceed one; without enforcement a zero-match scan can scan everything. Fuzzy checks the budget on every file after the first. (`src/grep/grep.rs:553-615`; `src/grep/fuzzy_grep.rs:104-109,156-166`)
- **FFF-0.11.0-GREP-030**: Behaviour. If a constrained single-pattern search completes empty, raw text is non-empty and no abort is set, it MUST retry the full raw query as literal text while retaining only FilePath constraints. Non-empty fallback results MUST set `literal_fallback=true`. (`src/grep/grep.rs:186-268`)
- **FFF-0.11.0-GREP-031**: Behaviour. Independently, a zero-file prefilter containing FilePath MUST retry without FilePath before the raw-literal fallback. Multi-pattern search MUST NOT broaden this way. (`src/grep/prefilter.rs:8-48,187-204`)
- **FFF-0.11.0-GREP-032**: Behaviour. Returned matches MUST follow eligible-file order and matcher-produced per-file order. Parallel chunk barriers preserve file-result collection in chunk input order; they do not introduce score ordering. (`src/grep/grep.rs:571-709`)
- **FFF-0.11.0-GREP-033**: Behaviour. Explicit `abort_signal` MUST override, rather than combine with, picker cancellation. Absence uses picker cancellation. (`src/file_picker.rs:1389-1401,1418-1432`)
- **FFF-0.11.0-GREP-034**: Behaviour. With `definitions` disabled, `is_definition` MUST always be false even if `classify_definitions=true`. With it enabled, classification applies only when requested and follows the modifier/keyword heuristics. (`src/grep/sink.rs:9-19`; `src/grep/classify.rs:8-131`)
- **FFF-0.11.0-GREP-035**: Behaviour. `page_limit=0` does not mean unlimited: after the first matching file is collected, `all_matches.len() >= 0` stops page collection. A zero per-file limit remains unlimited under GREP-026. (`src/grep/types.rs:246-260`; `src/grep/grep.rs:655-679`)

## 12. Memory maps, cache and resource bounds

- **FFF-0.11.0-CACHE-001**: Behaviour. Constants MUST be: grep/default content cap 10 MiB, bigram cap 2 MiB, small-repository cache byte cap 512 MiB and overflow capacity 1024. (`src/constants.rs:1-22`)
- **FFF-0.11.0-CACHE-002**: Behaviour. Auto cache budgets MUST use `(30000 files,512 MiB)` up to 10000 files, `(10000,256 MiB)` over 10000 through 50000, and `(5000,128 MiB)` over 50000. Each uses per-file cap 10 MiB. (`src/types.rs:978-1002`)
- **FFF-0.11.0-CACHE-003**: Behaviour. `ContentCacheBudget::default()` MUST be `new_for_repo(30000)`. `with_max_files(n)` applies n verbatim, including zero; `from_overrides` uses zero as “inherit”, and all-zero returns `None` to request post-scan auto-sizing. (`src/types.rs:1004-1048`)
- **FFF-0.11.0-CACHE-004**: Behaviour. `zero()` MUST disable all content reads by setting per-file size to zero. This differs from `with_max_files(0)`, which retains temporary-mmap/read search with zero persistent entries. (`src/types.rs:951-970,1004-1012,1067-1075`)
- **FFF-0.11.0-CACHE-005**: Behaviour. Persistent caching MUST be disabled on Windows. On non-Windows it is lazy and eligible only at or above 16 KiB on aarch64 or 4 KiB elsewhere, and no larger than budget per-file cap. (`src/types.rs:689-760`; `src/constants.rs:14-19`)
- **FFF-0.11.0-CACHE-006**: Defect. `enable_mmap_cache=true` does not pre-populate cache in this release: warmup invocation is commented out. It still reports configuration and participates in complex-rebuild checks. (`src/file_picker.rs:547-557`; `src/scan.rs:355-358`; `src/shared.rs:144-151`)
- **FFF-0.11.0-CACHE-007**: Behaviour. Cache-miss files MUST remain searchable. On non-Windows, size at least 1 MiB on macOS or 256 KiB elsewhere uses a per-worker transient mmap; smaller files use `read_exact` into a reusable vector. (`src/types.rs:762-809`; `src/constants.rs:34-41`)
- **FFF-0.11.0-CACHE-008**: Behaviour. Modification or deletion MUST invalidate persistent mmap content and adjust cache counters. Cloning an item MUST NOT clone its content pointer. (`src/types.rs:264-287,637-687`; `src/file_picker.rs:1777-1795`)
- **FFF-0.11.0-CACHE-009**: Internal. Cache admission checks count/bytes before atomic insertion and concurrent races are resolved by compare-exchange. Consequently byte/file limits are practical caps, not a strict real-time memory guarantee; mapped pages and scratch buffers add further memory. (`src/types.rs:720-759`; `src/grep/grep.rs:599-648`)
- **FFF-0.11.0-CACHE-010**: Behaviour. Bigram building MUST NOT use the persistent content mmap cache because it runs off-lock. It reads into per-thread buffers and releases those buffers after installation. (`src/index/bigram_filter.rs:1056-1078,1094-1099,1189-1199`)
- **FFF-0.11.0-CACHE-011**: Behaviour. Anonymous bigram slabs on Unix MUST use private read/write mappings and return trailing pages on truncate; allocation refusal MUST disable prefilter rather than abort. (`src/index/column_slab.rs:29-64,94-147`)
- **FFF-0.11.0-CACHE-012**: Behaviour. Grep callers MUST hold the picker read lock for as long as a cached-content slice is used. The public `grep` methods satisfy this when called through a picker guard; moving borrowed results beyond their picker lifetime is forbidden by Rust lifetimes. (`src/types.rs:711-720,776-783`)
- **FFF-0.11.0-CACHE-013**: Defect. A file truncated while mapped can raise SIGBUS on Unix. Watch invalidation mitigates but cannot eliminate a concurrent-truncate race, and transient mmaps have the same OS risk. The logging hook handles SIGSEGV, not SIGBUS. A host MUST NOT treat this crate as crash-safe against hostile concurrent truncation. (`src/types.rs:637-643,738-743,793-798`; `src/log.rs:27-76`)
- **FFF-0.11.0-CACHE-014**: Behaviour. Resource accounting MUST distinguish persistent map caps, transient maps, scratch vectors, path arenas and bigram slabs. `arena_bytes` reports only the chunked base store and two zeros, not total picker memory. (`src/file_picker.rs:760-770`; `src/index/bigram_filter.rs:750-756`)

## 13. LMDB state, readers and failure handling

- **FFF-0.11.0-DB-018**: Behaviour. Each tracker path MUST be created and canonicalised, then joined to a process-local weak environment pool. A live path with different label/map size/max-DB count MUST fail `EnvSpecMismatch`. (`src/dbs/env_pool.rs:62-104`)
- **FFF-0.11.0-DB-019**: Behaviour. Both environments MUST use 10 MiB maps, no-TLS read transactions and default maximum 1024 readers. `FFF_LMDB_MAX_READERS` MUST accept a trimmed integer of at least 126 and otherwise use 1024. (`src/dbs/env_pool.rs:93-104,223-249`)
- **FFF-0.11.0-DB-020**: Behaviour. Frecency MUST use unnamed single database (`MAX_DBS=0`) and erase data/lock files on open when `data.mdb` exceeds 12 MiB. Query uses 16 named-DB capacity and an 8 MiB erase threshold. (`src/dbs/frecency.rs:71-80`; `src/dbs/query_tracker.rs:89-95`; `src/dbs/env_pool.rs:252-270`)
- **FFF-0.11.0-DB-021**: Behaviour. Query named databases MUST be `query_file_associations`, `query_history` and `grep_query_history`; stored values use heed SerdeBincode representations. (`src/dbs/query_tracker.rs:105-125`)
- **FFF-0.11.0-DB-022**: Behaviour. New environment open MUST clear stale readers best-effort. `EnvAlreadyOpened` waits on the close event up to 100 iterations of 100 ms; selected transient I/O errors retry up to eight times with 50 ms sleeps. (`src/dbs/env_pool.rs:106-179,216-249`)
- **FFF-0.11.0-DB-023**: Behaviour. Named/unnamed DB opening MUST serialise DBI opens within an environment and first try a read transaction before taking a write transaction to create a missing database. (`src/dbs/lmdb.rs:155-196`; `src/dbs/env_pool.rs:191-197`)
- **FFF-0.11.0-DB-024**: Behaviour. `destroy` MUST refuse with `DbInUse` while another strong environment holder exists. Otherwise it removes the pool entry before filesystem deletion. (`src/dbs/env_pool.rs:199-213`; `src/shared.rs:508-540`)
- **FFF-0.11.0-DB-025**: Behaviour. Map-full writes MUST mark health degraded. Frecency put and query put/history paths commonly drop the write and return `Ok(())`; other LMDB failures MUST map to the specific `Error` variant. Callers MUST NOT assume every map-full is an Err. (`src/dbs/frecency.rs:278-315`; `src/dbs/query_tracker.rs:282-325,406-447`)
- **FFF-0.11.0-DB-026**: Behaviour. Health starts pending and becomes healthy only after the GC attempt. Pending is unhealthy for `get_health`; purge errors are logged and do not prevent healthy marking. (`src/dbs/lmdb.rs:15-65,67-109`; `src/dbs/db_healthcheck.rs:16-39`)
- **FFF-0.11.0-DB-027**: Defect. Frecency's `SIZE_CAP_BYTES` comment says 8 MiB but its operative value is 12 MiB. The value in code MUST govern 0.11.0 compatibility. (`src/dbs/frecency.rs:73-80`)

## 14. Git status and commit recency

- **FFF-0.11.0-GIT-001**: Behaviour. Initial status MUST include untracked files recursively and exclude submodules, but need not enumerate unmodified files because absent initial status means clean. Explicit refresh MUST additionally include unmodified entries. (`src/git.rs:24-45`)
- **FFF-0.11.0-GIT-002**: Behaviour. Status paths MUST be absolute and normalised against the discovered workdir. A bare repository yields an empty status cache. The lookup compares absolute paths as text. When the base path goes through a symbolic link, no path is equal to the one that git reports, so on systems other than Windows every file, also an untracked one, has no status and counts as clean. (`src/git.rs:64-92,113-146`; `src/file_picker.rs:1045-1058`)
- **FFF-0.11.0-GIT-003**: Behaviour. Refresh MUST wait for `.git/index.lock` at 10 ms intervals for at most 500 ms, then proceed with warning. Work after lock release is performed off the picker write lock, and stale picker identity discards application by returning zero. (`src/shared.rs:18-44,350-403`)
- **FFF-0.11.0-GIT-004**: Behaviour. One-path status refresh MUST use `status_file`; multiple paths use status pathspecs. Paths outside the workdir produce strip-prefix/git errors. (`src/git.rs:113-146`; `src/shared.rs:405-434`)
- **FFF-0.11.0-GIT-005**: Behaviour. `format_git_status_opt` priority MUST be untracked, modified, deleted, renamed, staged new/modified/deleted, ignored, then clean for empty status. All other states map to `None` and `format_git_status` maps that to `unknown`. (`src/git.rs:160-193`)
- **FFF-0.11.0-GIT-006**: Behaviour. `GitRecencyConfig::default()` MUST be enabled, ten commits and at most 50 deltas per commit; configured commits MUST be capped at 128. (`src/git_recency.rs:5-24,41-43`)
- **FFF-0.11.0-GIT-007**: Behaviour. Recency MUST be absent when disabled, zero commits, unborn HEAD or failed setup. Merge commits and commits with more than the delta cap MUST be skipped; the walk budget is `max(5*max_commits,64)`. (`src/git_recency.rs:25-93`)
- **FFF-0.11.0-GIT-008**: Behaviour. On a non-base branch, recency MUST hide the merge base. Base resolution order is `origin/HEAD`, configured `init.defaultBranch`, `main`, `master`, preferring remote branch resolution. (`src/git_recency.rs:47-54,143-176`)
- **FFF-0.11.0-GIT-009**: Behaviour. Each qualifying delta MUST increment its new-path, falling back to old-path, score by one with `i16` saturation. Subdirectory pickers MUST restrict diff pathspec and translate to picker-relative paths. (`src/git_recency.rs:76-125,136-141`)
- **FFF-0.11.0-GIT-010**: Behaviour. Applying recency MUST first zero all file scores when enabled, then apply available results; a vanished window therefore removes stale boosts. Disabled configuration leaves existing values unchanged. (`src/file_picker.rs:1574-1598`)
- **FFF-0.11.0-GIT-011**: Behaviour. One serial git worker MUST coalesce paths in a set and a full-rescan flag. Full rescan takes priority over accumulated paths; shutdown wakes but is not joined. (`src/git_status_worker.rs:8-120`; `src/file_picker.rs:1978-1987`)
- **FFF-0.11.0-GIT-012**: Behaviour. Construction MUST tune process-global libgit2 once by disabling strict hash verification and setting tree object cache limit to 8 MiB. This assumes trusted local objects and is a security-relevant process-wide side effect. (`src/git.rs:9-22`; `src/file_picker.rs:874-876`)

## 15. OS watcher, subscriptions and event semantics

### 15.1 Background event processing

- **FFF-0.11.0-WATCH-001**: Behaviour. OS watching MUST default on, debounce for 50 ms with a 25 ms tick, subscribe only to core events and ignore read/open/read-close noise. macOS and Windows use a recursive watch; other platforms use non-recursive per-directory watches. (`src/watcher/background_watcher.rs:39-42,74-89,175-242,373-385`)
- **FFF-0.11.0-WATCH-002**: Behaviour. Linux/non-recursive setup MUST stop registering after 16 consecutive watch failures; new directories are registered before their subtree walk. (`src/watcher/background_watcher.rs:241-289,121-159`)
- **FFF-0.11.0-WATCH-003**: Behaviour. Changed `.ignore` or `.gitignore` outside an ignored parent MUST request a full rescan. Kernel event loss MUST request rescan unless the event has fewer than 16 known non-directory, non-ignored paths or throttling forces incremental handling. (`src/watcher/background_watcher.rs:373-438`)
- **FFF-0.11.0-WATCH-004**: Behaviour. More than 4096 affected paths in one batch MUST request full rescan. Overflow insertion rejection or excess MUST also request rescan, with admitted/throttled outcomes controlling propagation. (`src/watcher/background_watcher.rs:498-510,611-687`)
- **FFF-0.11.0-WATCH-005**: Behaviour. Removes MUST consult event kind and current disk existence, tombstone files/directories, and refresh metadata and binary state for existing modifications. New directory contents MUST be walked and inserted incrementally. (`src/watcher/background_watcher.rs:448-651,783-886`)
- **FFF-0.11.0-WATCH-006**: Behaviour. Ignore filtering MUST prefer zlob reusable rules; otherwise use libgit2 ignore checks, or base-relative non-code substrings without a repository. (`src/watcher/background_watcher.rs:911-953`)
- **FFF-0.11.0-WATCH-007**: Behaviour. Watched git status triggers MUST be `index`, `index.lock`, `HEAD`, `logs/HEAD`, `MERGE_HEAD`, `CHERRY_PICK_HEAD` and `REVERT_HEAD`; ref-only and commit-message changes do not trigger a full status refresh. (`src/watcher/background_watcher.rs:963-1030`)
- **FFF-0.11.0-WATCH-008**: Behaviour. Explicit OS rename pairs MUST take precedence. Inferred renames MUST pair only a unique removed and unique added `(size,mtime)` identity inside base. Cross-base moves remain create/remove, and ambiguous identities MUST NOT pair. (`src/watcher/background_watcher.rs:1032-1154`)

### 15.2 External watch API

- **FFF-0.11.0-WATCH-009**: Public. `SharedFilePicker::watch(pattern,options,callback)` MUST require an initialised picker, enabled watcher and ready signal before subscribing. Otherwise it returns `FilePickerMissing`, `WatcherDisabled` or `WatcherNotReady`. (`src/shared.rs:285-319`)
- **FFF-0.11.0-WATCH-010**: Behaviour. Empty subscription pattern MUST watch the whole tree. Wildcards become glob matchers, existing directories become subtree matchers and other paths exact matchers. (`src/watcher/watch.rs:72-108`)
- **FFF-0.11.0-WATCH-011**: Behaviour. Patterns and ignore entries MUST remain inside base after tilde expansion. Parent components MUST be rejected; absolute paths require base stripping, with canonical retry. Invalid globs/outside paths MUST return `InvalidGlobPattern`. (`src/watcher/watch.rs:122-188`)
- **FFF-0.11.0-WATCH-012**: Behaviour. Non-glob ignore entries MUST be path prefixes; glob ignores compile under the active backend. Matching subscription ignores MUST be subtracted after positive matching. (`src/watcher/watch.rs:110-120,157-244`)
- **FFF-0.11.0-WATCH-013**: Behaviour. Deliveries MUST preserve raw event order within each filtered batch, batch at most 128 events without coalescing duplicates, and name paths absolutely. Rename matching MUST consider both source and destination. (`src/watcher/watch.rs:468-550,822-892`)
- **FFF-0.11.0-WATCH-014**: Behaviour. Rescan events MUST broadcast to all active subscriptions, with path equal to base, independently of normal pattern and ignored visibility. (`src/watcher/watch.rs:552-563,503-520`)
- **FFF-0.11.0-WATCH-015**: Behaviour. Dispatcher MUST run callbacks on one dedicated thread, catch callback panics and continue. `unwatch` deactivates immediately; `shutdown` does not wait; `shutdown_watches_and_wait` drains unless called from the dispatcher itself. (`src/watcher/watch.rs:271-367,423-451`)
- **FFF-0.11.0-WATCH-016**: Behaviour. IDs MUST begin at one and increase through a process-global atomic. Rebase MUST retain relative subscriptions, increment epoch, drain old queued callbacks and suppress stale epoch deliveries that are still queued. A delivery that has already passed the epoch check can still call back while the rebase waits for the drain. (`src/watcher/watch.rs:384-420,453-466`)
- **FFF-0.11.0-WATCH-017**: Defect. Background batch events are accumulated in an `AHashMap` before dispatch, so cross-path ordering is not determined solely by kernel order. Only post-filter vector order is stable. (`src/watcher/background_watcher.rs:540-545,674-686`; `src/watcher/watch.rs:525-535`)

## 16. Lifecycle, rescan and concurrency

- **FFF-0.11.0-LIFE-001**: Behaviour. `FilePicker` is not safe for unsynchronised concurrent use; concurrent clients MUST use `SharedFilePicker` guards. Borrowed search/grep results MUST remain within the picker guard lifetime. (`src/file_picker.rs:26-30`; `src/shared.rs:59-85,119-126`)
- **FFF-0.11.0-LIFE-002**: Behaviour. Async creation MUST pre-arm scanning, rebase watches, publish the picker, replace/drop old state and spawn scanning on the dedicated background pool. (`src/file_picker.rs:938-1009`; `src/parallelism.rs:8-33`)
- **FFF-0.11.0-LIFE-003**: Behaviour. The scan MUST commit the new file sync before post-scan work, then clear scanning so base files are searchable; watcher installation follows optional indexing/binary sniffing. A cancelled scan MUST discard uncommitted output. (`src/scan.rs:152-271`)
- **FFF-0.11.0-LIFE-004**: Behaviour. Only one post-scan snapshot MAY be active. It holds Arc-backed allocations alive and prevents a second snapshot; dropping it clears post-scan active state. (`src/file_picker.rs:1480-1519,2003-2035`)
- **FFF-0.11.0-LIFE-005**: Behaviour. `wait_for_scan`, `wait_for_watcher` and `wait_for_indexing_complete` MUST poll every 10 ms, return false on timeout and true immediately when no picker exists. Watcher wait does not imply post-scan completion. (`src/shared.rs:46-57,153-203`)
- **FFF-0.11.0-LIFE-006**: Behaviour. A rescan requested during scanning or post-scan MUST set `rescan_pending`; one follow-up is drained after the job. The busy check and the start of a scan are separate steps, so two rescans can overlap and a deferred request can miss the drain (section 21). Public explicit requests bypass throttling but refresh its cooldown. (`src/shared.rs:205-263`; `src/scan.rs:273-293`)
- **FFF-0.11.0-LIFE-007**: Behaviour. Watcher rescans MUST be admitted no more often than every 30 seconds. A non-git index with at least one million live files uses five minutes. Admission uses an atomic compare-exchange. (`src/rescan_throttle.rs:8-63`; `src/constants.rs:24-32`)
- **FFF-0.11.0-LIFE-008**: Behaviour. `cancel` and picker drop MUST set cancellation; drop MUST also signal git worker shutdown. `stop_background_monitor` MUST stop notify non-blockingly and clear watcher readiness. (`src/file_picker.rs:1898-1909,1978-1987`)
- **FFF-0.11.0-LIFE-009**: Defect. `BackgroundWatcher` documentation says all threads are joined before stop/drop, but `stop` drops both owner and debouncer control handles without joining. The operative contract is non-blocking shutdown signalling and eventual thread exit, not synchronous quiescence. (`src/watcher/background_watcher.rs:22-28,299-325`)
- **FFF-0.11.0-LIFE-010**: Behaviour. Dedicated pools MUST size background threads to `max(available_parallelism/2,2)` and search threads to performance cores on macOS or logical parallelism elsewhere, falling back to four. macOS workers request user-initiated QoS. (`src/parallelism.rs:8-84`)
- **FFF-0.11.0-LIFE-011**: Behaviour. Rescan counters MUST exist in all builds but return zero unless custom cfg `rescan_stats` is set. Debug builds and `rescan-stats` enable it through `build.rs`. (`src/rescan_stats.rs:1-5,129-183`; `build.rs:6-13`)
- **FFF-0.11.0-LIFE-012**: Behaviour. `RescanReason` MUST expose six reasons and lowercase strings; `RescanStats` MUST support total, throttled, per-reason lookup, watcher-triggered and saturating delta. (`src/rescan_stats.rs:7-127`)
- **FFF-0.11.0-LIFE-013**: Defect. Synchronous `collect_files` sets scanning true but has no clearing guard around a walker `Err`; such an early error can leave the flag true. Async jobs do clear through `ScanningGuard`. (`src/file_picker.rs:1019-1071`; `src/scan.rs:362-377`)

## 17. Features and build modes

| Feature | Default | Normative effect |
|---|---|---|
| `ripgrep` | yes | pure-Rust ignore/globset walker and glob |
| `zlob` | no | zlob walker/glob; takes precedence and requires Zig |
| `definitions` | no | exports classifiers and enables requested annotations |
| `rescan-stats` | no | enables counters in non-debug builds |
| `mimalloc-collect` | no | exports tuning and collects background allocator buffers |
| `ffi` | no | declared only; no cfg-gated FFI body in this package |

(`Cargo.toml.orig:37-56`; `src/grep/mod.rs:17-20`; `src/file_picker.rs:2442-2471`)

- **FFF-0.11.0-FEAT-001**: Behaviour. A build with neither `ripgrep` nor `zlob` MUST fail at compile time with the explicit feature error. (`src/lib.rs:100-104`)
- **FFF-0.11.0-FEAT-002**: Behaviour. Default builds MUST enable ripgrep. `--no-default-features --features zlob` is the alternative documented by upstream. (`Cargo.toml.orig:37-56`)
- **FFF-0.11.0-FEAT-003**: Behaviour. `zlob` build script MUST panic when `zig version` cannot be started. It does not read the exit status, so a `zig` that starts and fails does not stop the build here; the README specifies Zig 0.16.0. Windows MSVC additionally links CRT libraries. (`build.rs:15-53`; `README.md:5-6`)
- **FFF-0.11.0-FEAT-004**: Behaviour. `definitions` MUST export `is_definition_line` and `is_import_line`; without it these functions are not exported by the grep module and match annotations stay false. (`src/grep/mod.rs:17-20`; `src/grep/sink.rs:9-19`)
- **FFF-0.11.0-FEAT-005**: Behaviour. `mimalloc-collect` MUST expose `tune_mimalloc`, honour user large-page environment overrides, and broadcast forced collection to background workers and the calling thread. (`src/file_picker.rs:2442-2471`)
- **FFF-0.11.0-FEAT-006**: Open. Declaring `ffi` alone MUST NOT be interpreted as a specified C ABI. No exported C functions or FFI types are present in this package's Rust source. (`Cargo.toml:28-42`; source-wide feature-gate review)
- **FFF-0.11.0-FEAT-007**: Behaviour. `rescan-stats` and `mimalloc-collect` are not interchangeable with internal cfg/custom allocator wrappers. Tests for release counters MUST check `RESCAN_STATS_ENABLED` before expecting nonzero statistics. (`build.rs:6-13`; `src/rescan_stats.rs:1-5`)

## 18. Error behaviour and invariants

- **FFF-0.11.0-ERR-001**: Public. `Error` variants MUST cover thread panic, invalid path, root refusal, missing picker, lock acquisition, filesystem/DB removal, DB environment/spec/in-use/operation failures, watcher startup/state/rebase/dispatcher, prefix, git, walking and invalid glob as declared at `src/error.rs:3-130`.
- **FFF-0.11.0-ERR-002**: Behaviour. Public synchronous constructors and explicit tracker operations MUST return structured errors where declared. Async scanning and watcher failures after spawn MUST be logged; `new_with_shared_state` does not wait to report them synchronously. (`src/scan.rs:167-181,248-270`)
- **FFF-0.11.0-ERR-003**: Behaviour. Read-only score lookup failures in frecency MUST degrade to zero access history; invalid UTF-8 key paths return errors for explicit access/tracking operations. (`src/dbs/frecency.rs:227-243,373-380`)
- **FFF-0.11.0-ERR-004**: Behaviour. File-open/read failures during individual grep reads MUST yield no content for that file, not abort the entire result. Searcher errors are logged and produce accumulated per-file matches. (`src/types.rs:768-809`; `src/grep/grep.rs:420-445,621-644`)
- **FFF-0.11.0-ERR-005**: Behaviour. Incremental create/modify MUST return `None` when metadata is unavailable, indexing capacity rejects insertion or state is otherwise unusable; watcher code interprets this as rescan pressure. (`src/file_picker.rs:1640-1775`; `src/watcher/background_watcher.rs:611-667`)
- **FFF-0.11.0-ERR-006**: Behaviour. Invalid regex, invalid glob and invalid callback pattern MUST follow their distinct paths: literal regex fallback, all-false constraint glob and `InvalidGlobPattern` respectively. (`src/grep/grep.rs:296-337`; `src/index/constraints.rs:511-556`; `src/watcher/watch.rs:92-99`)
- **FFF-0.11.0-ERR-007**: Behaviour. Search result vectors `items`, `scores` and `match_byte_offsets` for file search MUST have equal lengths on return. Each grep match MUST point to an existing returned file. (`src/file_picker.rs:1146-1172`; `src/grep/types.rs:243-252`)
- **FFF-0.11.0-ERR-008**: Behaviour. Destruction MUST NOT silently delete an environment shared by another live tracker. It either returns `DbInUse`, restores the shared tracker on destroy setup failure, or returns the removed path. (`src/shared.rs:508-540`; `src/dbs/env_pool.rs:199-213`)

## 19. Compatibility limits and open questions

- **FFF-0.11.0-COMPAT-001**: Open. Exact query lexical grammar, location semantics and parser config differences require a separately pinned `fff-query-parser` 0.11.0 specification. The semantics after parsing in sections 5 and 8–11 remain controlled here. (`src/lib.rs:177`; `src/grep/grep.rs:491-514`)
- **FFF-0.11.0-COMPAT-002**: Open. Primitive neo_frizbee scoring and matching across Unicode, platforms and SIMD backends require version-pinned dependency vectors. Composite formulas alone do not define base scores. (`src/score.rs:54-131,638-647`)
- **FFF-0.11.0-COMPAT-003**: Open. Exact line-search iteration semantics for zero-width regexes, unusual multiline blobs and mixed empty multi-patterns require `fff-grep`/Aho–Corasick conformance vectors. (`src/grep/regex.rs:34-58`; `src/grep/multi_pattern.rs:24-38`)
- **FFF-0.11.0-COMPAT-004**: Behaviour. Stable tie order MUST NOT be claimed beyond the explicit comparators. Tests SHOULD normalise residual ties or record actual 0.11.0 order separately from contractual order. (`src/score.rs:990-1055`; `src/file_picker.rs:1334-1336`)
- **FFF-0.11.0-COMPAT-005**: Behaviour. Tests MUST distinguish initial searchability from full indexing readiness. Binary classification and bigram data can still change after `wait_for_scan`; use `wait_for_indexing_complete` for those assertions. (`src/scan.rs:213-240`; `tests/real_binary_fixtures.rs:160-216`)
- **FFF-0.11.0-COMPAT-006**: Behaviour. Platform suites MUST vary path separator, mmap thresholds, watcher strategy, hidden handling and Windows path canonicalisation. They MUST NOT assume Linux watcher tests execute on macOS or Windows. (`src/constants.rs:14-48`; `src/watcher/background_watcher.rs:74-89`; `tests/watcher_thread_lifecycle_test.rs:1`)
- **FFF-0.11.0-COMPAT-007**: Open. Zlob behavioural equivalence was not exercised in the recorded default-build run and requires Zig 0.16.0 plus independent traversal/glob probes. (`README.md:5-6`; `src/walk/zlob.rs:13-123`)
- **FFF-0.11.0-COMPAT-008**: Behaviour. No stable on-disk migration guarantee beyond current BLAKE3 keys and SerdeBincode values is established. Database compatibility tests MUST create fresh directories rather than assume forward/backward schema migration. (`src/dbs/frecency.rs:227-243`; `src/dbs/query_tracker.rs:144-194`)
- **FFF-0.11.0-COMPAT-009**: Behaviour. Strict resource tests MUST allow asynchronous admission counters and OS page caching. Logical caps, allocated bytes and resident memory are different measures. (`src/types.rs:942-1049`; `src/index/column_slab.rs:29-64`)

## 20. Conformance and validation

### 20.1 Commands executed for this specification

Environment: macOS, `rustc 1.100.1 (20ddd0171 2026-11-25)`, `cargo 1.100.1 (3acc79c0c 2026-11-05)`. `fresh-target` supplied a fresh Cargo target per run and mbx 2.6.2 build caching. No source file was edited for testing.

```text
shasum -a 256 "$HOME/.cargo/registry/cache/index.crates.io-1949cf8c6b5b557f/fff-search-0.11.0.crate"
=> a80ed5bdfa89cc81cb314374a4460da880d68e4c81d9574a587f28757a9c943e
```

```text
fresh-target cargo test --locked --lib
=> test result: ok. 154 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

```text
fresh-target cargo test --locked \
  --test dotdir_glob_constraint_test \
  --test path_separator_constraint_test \
  --test grep_integration \
  --test invalid_utf8_paths \
  --test overflow_frecency_segfault \
  --test explicit_cache_budget \
  --test lmdb_env_pool \
  --test git_recency_integration
=> 94 passed across eight binaries: 1+2+3+74+3+4+1+6; 0 failed
```

- **FFF-0.11.0-CONF-001**: Behaviour. A conformance baseline MUST verify the archive checksum before using an executable oracle.
- **FFF-0.11.0-CONF-002**: Behaviour. Baseline tests MUST run with `--locked` against the packaged `Cargo.lock`; unrecorded stress, fuzz, platform-specific, zlob and remaining integration tests MUST NOT be claimed as executed here.
- **FFF-0.11.0-CONF-003**: Behaviour. Tests MUST use real temporary files, real LMDB and real git repositories. No mock matcher, fake filesystem or fake database is authorised as a substitute for end-to-end behavioural evidence.

### 20.2 Recommended independent conformance layers

1. **Parser adaptation:** construct `FFFQuery` values directly for evaluator tests; test textual parsing separately with the pinned parser.
2. **Walker fixtures:** compare git/non-git roots, hidden paths, empty directories, ignore layers, symlinks and invalid UTF-8 names.
3. **Score golden vectors:** record every `Score` field and exact order, including residual ties and all pagination boundaries.
4. **Content golden vectors:** compare matches, highlights, context, file references, cursors, fallback flags and file counts.
5. **State vectors:** use controlled timestamps where possible, real LMDB for persistence and real git histories for recency.
6. **Lifecycle vectors:** wait for explicit readiness, check cancellation and eventual watcher exit, and do not assert synchronous joining.
7. **Safety vectors:** test allocation refusal through the included bigram unit case; do not deliberately trigger SIGBUS in a shared host process.

- **FFF-0.11.0-CONF-004**: Behaviour. Score vectors MUST include exact filename, fallback fuzzy filename with cap 30, special entry point, path alignment, modified git, recency, current file, combo branches, distance cap and frecency-only variants. (`src/score.rs:704-1055`)
- **FFF-0.11.0-CONF-005**: Behaviour. Content vectors MUST include ASCII case modes, non-ASCII bytes, NUL binary, empty files, size caps, 512-byte truncation, CRLF, multiline, invalid regex, fuzzy filters and mid-file page boundaries. (`src/grep/sink.rs:30-175`; `tests/grep_integration.rs`; `src/grep/grep.rs:186-268`)
- **FFF-0.11.0-CONF-006**: Behaviour. Bug-for-bug tests for sections marked Defect MUST be named separately and MUST NOT prevent a repaired implementation from reporting its intentional divergence.

### 20.3 Minimum vector matrix

The following matrix binds broad requirements to concrete observable cases. Each row SHOULD produce serialisable expected values and cite its generator inputs.

| Area | Required fixture or operation | Essential assertions |
|---|---|---|
| empty query | live/deleted files with varied access, modification and recency | frecency-only formula and live counts |
| one byte | `Text("x")` | no fuzzy match phase; frecency ordering |
| multi-part | three independently scored path parts | narrowing and FUZZY-009 recurrence |
| filename exact | same text in dirname and basename | exact/fuzzy bonuses and match type |
| filename fallback | path-only hit plus independent basename score | capped, quality-scaled bonus |
| path alignment | suffix common lengths 10 and 11, coverage 29% and 30% | strict threshold boundaries |
| pagination | offsets 0, 1 and total; limits 0, 1 and total | page totals plus SCORE-023 defect |
| constraints | several extensions, negated glob and path suffix | extension OR, remaining AND, negation |
| paths | Unicode names, invalid UTF-8 where supported, both separators | no panic, canonical paths, boundary rules |
| binary | known suffix, NUL in every size region, NUL-free unknown suffix | index and grep eligibility |
| plain grep | adjacent and overlapping occurrences | one line result with complete highlights |
| regex | invalid syntax and zero-width expressions | literal fallback and dependency-pinned line behaviour |
| fuzzy grep | exact, transposed, sparse and invalid-UTF-8 lines | thresholds, scores, skipped lines |
| multi grep | literal alternatives, casing mixture, empty cases | OR results, ASCII casing, candidate defect |
| context | first/last lines and multiline match | chronology and multiline context composition |
| cache | zero files, zero bytes, auto buckets and transient thresholds | eligibility and preserved search fallback |
| history | same file, changed file, 129 entries and rename | counts, replacement, FIFO cap, history copying |
| frecency | threshold instants, interpolation and >10 access sum | integer rounding and mode-specific decay |
| git recency | merge, oversized commit, repeated path, subdirectory | skipped commits, saturation and relative keys |
| watch | exact/glob/tree filters, rename both directions, 129 events | filtering, 128 batching, no coalescing |
| shutdown | callback panic, self-unwatch and rebase during callback | survival, no deadlock, stale epoch suppression |

For output comparisons, include at least:

```text
File search: canonical path, every Score field, highlight ranges,
             total_matched, total_files/total_dirs and location.
Grep: canonical path-to-file_index mapping, line/column/absolute offset,
      display text, every span, fuzzy score, definition flag, both contexts,
      every result counter, next_file_offset and both fallback indicators.
Watch: monotonically assigned id, absolute path, kind, optional source,
       callback batch sizes and subscription active state.
```

Conformance tooling SHOULD use a single thread for diagnostic reproduction, then check thread-count invariance where the contract is deterministic. It SHOULD capture elapsed budgets as ranges rather than exact wall-clock times. Filesystem watcher tests MUST await state changes rather than assume notification latency.

- **FFF-0.11.0-CONF-007**: Behaviour. Golden vectors MUST NOT be regenerated merely to make a changed implementation pass. Every intentional change MUST identify the governing source requirement and, where applicable, its defect classification.
- **FFF-0.11.0-CONF-008**: Behaviour. Conformance authors MUST NOT convert internal allocation layout into required byte-for-byte ABI layout. Public Rust types are version-specific, but no stable C ABI or `repr(C)` general guarantee is declared.
- **FFF-0.11.0-CONF-009**: Behaviour. A complete result comparison MUST include absence of matches and nonzero resume cursors after time/abort termination, not only positive examples. (`src/grep/grep.rs:686-709`; `tests/grep_time_budget_zero_match.rs:12-104`)
- **FFF-0.11.0-CONF-010**: Behaviour. Tests requiring a clean environment MUST disable watching and use fresh temporary database paths. Shared environment pooling and background watcher activity otherwise survive beyond one individual operation. (`src/shared.rs:437-540`; `src/dbs/env_pool.rs:62-104`)

## 21. Consolidated internal observations and known defects

| Area | Observation or defect | Compatibility treatment |
|---|---|---|
| multi-pattern bigrams | an unusable alternative can be omitted from candidates | INDEX-013; conservative repair disables filter |
| multi-part fuzzy mean | repeated division by total parts | FUZZY-009; strict reproduction optional |
| all-short Parts | file returns none, directory uses frecency | FUZZY-010 |
| fuzzy content index | the filter can lose a match that has the full number of allowed typos, for example a file with `plxtfxrm` for the query `platform` | INDEX-010, INDEX-012; results differ with and without the index |
| combo product | `open_count as i32 * multiplier` can overflow at extreme values: a panic in a build with overflow checks, a wrapped value in one without | SCORE-009, SCORE-011 |
| combo below the threshold | the branch that adds `open_count*5` cannot run: the tracker has already removed the entry | SCORE-009; strict reproduction adds 0 |
| overlapping rescans | `new_rescan` checks the scan flags and `spawn` sets them later, so two scans can run although a comment promises a single one | LIFE-006; from the source and a TLA+ model, not seen in a run |
| forgotten rescan | `rescan_pending` can be set after the last drain; the request then waits for another scan | LIFE-006; from the source and a TLA+ model, not seen in a run |
| exact dirname | the compared name ends in `/`, so a query without it never gets the exact bonus | SCORE-014 |
| mixed zero limit | defaults to 100 instead of unlimited | SCORE-016 |
| large-limit pagination | nonzero offset can be ignored when limit covers all results | SCORE-023 |
| zero grep page limit | stops after the first matching file, not unlimited | GREP-035 |
| fuzzy context | always absent | GREP-021 |
| mmap warmup | option does not pre-populate | CACHE-006 |
| mmap truncation | concurrent truncation can SIGBUS | CACHE-013; host isolation required |
| frecency cap comment | operative threshold 12 MiB, comment 8 MiB | DB-027 |
| watcher join comment | actual stop is non-blocking | LIFE-009 |
| synchronous scan error | scanning flag may remain true | LIFE-013 |
| event cross-path order | AHashMap iteration affects dispatch order | WATCH-017 |
| base path through a symbolic link | git status is lost for every file, git recency is not | GIT-002; use the canonical base path |
| zlob partial-walk comment | error returns no partial `WalkOutput` | WALK-009 |

These entries MUST NOT be hidden inside performance promises or silently converted into unspecified behaviour.

## 22. Traceability summary

| Requirement area | Count | Specification sections |
|---|---:|---|
| PROV | 7 | 1–2 |
| SCOPE | 8 | 3 |
| API | 25 | 4 |
| QUERY | 15 | 5 |
| WALK | 20 | 6 |
| INDEX | 13 | 7 |
| FUZZY | 11 | 8 |
| SCORE | 23 | 9 |
| DB | 27 | 10, 13 |
| GREP | 35 | 11 |
| CACHE | 14 | 12 |
| GIT | 12 | 14 |
| WATCH | 17 | 15 |
| LIFE | 13 | 16 |
| FEAT | 7 | 17 |
| ERR | 8 | 18 |
| COMPAT | 9 | 19 |
| CONF | 10 | 20 |
| **Total** | **274** | **18 areas** |

Requirement IDs are unique by construction and validated with the commands reported in the final verification note. Source coverage spans public construction/search types, parser adaptation, both walker adapters, candidate generation, composite scoring, LMDB, git, both watcher layers, build features and all requested resource/lifecycle areas.

