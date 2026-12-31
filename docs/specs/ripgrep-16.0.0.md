# ripgrep 16.0.0: command-line behavioural specification

| Item | Value |
|------|-------|
| Product | BurntSushi `ripgrep` command-line program (`rg`) |
| Version | 16.0.0 |
| Source commit | `669cb4c755db20b26c3af3d923c042ae224c7496` (peeled tag `16.0.0`) |
| Annotated tag object | `68069f88a80c072663be2c3405aa0fc724d6a796` |
| Reference binary | `/opt/homebrew/bin/rg` (observed Homebrew Apple Silicon build) |
| Tracking | terraphim-clients#725 |

Where this document and its pinned source disagree, the pinned source wins and
this document has a defect. Platform, terminal and optional-feature differences
are explicitly scoped rather than treated as universal guarantees.

## 1. Status, scope and normative language

This document specifies the user-observable command-line behaviour of ripgrep
16.0.0 for independent implementers and conformance-test authors. It does not
specify a general compatibility contract for later ripgrep releases.

### 1.1 Non-goals

This specification does not define the Rust implementation as an independent
library API, future versions, comparative performance, POSIX `grep`, the
`ignore` crate as a separate specification, or fff-search's optional
`ripgrep` feature. Those dependencies and integrations are specified only so
far as they affect `rg`'s observable behaviour. Internal implementation facts
in section 12 do not become additional compatibility guarantees.

- **RG-16.0.0-META-001.** The authoritative source is annotated tag `16.0.0`
  with tag object `68069f88a80c072663be2c3405aa0fc724d6a796`, peeled to
  commit `669cb4c755db20b26c3af3d923c042ae224c7496`.
- **RG-16.0.0-META-002.** A compatible implementation MUST implement the
  accepted argument language and the selected search, filtering, output and
  diagnostic behaviours in this document. It need not share Rust internals.
- **RG-16.0.0-META-003.** "MUST", "MUST NOT", "SHOULD" and "MAY" state
  requirements for compatibility with this release, not promises by upstream
  that the same behaviour will remain stable in another release.
- **RG-16.0.0-META-004.** Items labelled observations, heuristics or
  measurements MUST NOT be treated as stronger ordering, performance or
  resource-use guarantees than the cited source actually provides.
- **RG-16.0.0-META-005.** Source citations are relative to
  the repository root of the pinned `16.0.0` tag (and therefore resolve to
  paths in that source tree, not to an implementation machine's working
  directory). The principal option authority is
  `crates/core/flags/defs.rs:44-156`, together with each cited `Flag`
  implementation.
- **RG-16.0.0-META-006.** Since environment and build features affect results,
  a test corpus MUST record the executable version, feature flags, operating
  system, relevant environment variables, terminal status and working
  directory.

The installed reference executable was `/opt/homebrew/bin/rg`. Its long version
output reports `ripgrep 16.0.0`, `features:+pcre2`, `simd(compile):+NEON`,
`simd(runtime):+NEON`, and PCRE2 10.45 with JIT available. These are
measurements of one Apple Silicon Homebrew build, not universal features of
16.0.0. The only ripgrep Cargo feature is `pcre2 = ["grep/pcre2"]`
(`Cargo.toml:73-75`). Version formatting is in
`crates/core/flags/doc/version.rs:1-88`.

## 2. Invocation and argument parsing

### 2.1 Grammar and precedence

The accepted forms are:

```text
rg [OPTIONS] PATTERN [PATH ...]
rg [OPTIONS] -e PATTERN ... [PATH ...]
rg [OPTIONS] -f PATTERNFILE ... [PATH ...]
rg [OPTIONS] --files [PATH ...]
rg [OPTIONS] --generate KIND
rg [OPTIONS] --type-list
command | rg [OPTIONS] PATTERN
rg [OPTIONS] --help
rg [OPTIONS] --version
```

This is the source-generated synopsis in
`crates/core/flags/doc/template.long.help:12-20` and
`crates/core/flags/doc/template.rg.1:8-29`.

- **RG-16.0.0-CLI-001.** The parser MUST accept `--long`, `--long=value`,
  short options, attached short values such as `-M4`, and short clusters whose
  final value-taking option may consume the remainder. It MUST recognise `--`
  as the end of options. The parser is implemented by
  `crates/core/flags/parse.rs:218-293` using `lexopt`.
- **RG-16.0.0-CLI-002.** A long option that takes a value MUST consume the next
  argument even when that value begins with `-`. Values may also follow `=`.
- **RG-16.0.0-CLI-003.** Pattern strings MUST be valid UTF-8. Unix paths and
  option values documented as paths need not be UTF-8. See
  `crates/core/flags/defs.rs:6206-6258` and the conversions at `7949-7986`.
- **RG-16.0.0-CLI-004.** Unrecognised options and missing or malformed values
  MUST fail before searching with status 2. Unrecognised long options MAY add
  "similar flags that are available" suggestions computed from trigram
  similarity (`crates/core/flags/parse.rs:263-290,407-479`). Diagnostics MUST
  NOT depend on that suggestion algorithm remaining unchanged across releases.
- **RG-16.0.0-CLI-005.** Unless an option has explicit non-order-dependent
  semantics, the last conflicting option MUST win. Negated names in the option
  catalogue are switches even where the affirmative form accepts a value
  (`crates/core/flags/parse.rs:276-290`).
- **RG-16.0.0-CLI-006.** `-h` and `--help` MUST produce short and long help
  respectively. `-V` and `--version` MUST produce short and long version
  information. These special modes short-circuit configuration loading and
  high-level initialisation (`crates/core/flags/parse.rs:75-90`).
- **RG-16.0.0-CLI-007.** Another special mode in the same parse MUST replace
  the earlier special mode. `--pcre2-version` MUST print PCRE2 information and
  exit 0 when available, or an explanatory error with status 1 when unavailable
  (`crates/core/main.rs:396-416`).
- **RG-16.0.0-CLI-008.** Search-output modes MUST override one another in
  argument order. The last mode wins between search and non-search modes too:
  `--files -c x` counts matches of `x`, and `-c --files x` lists files. The
  binary does this for `-c`, `-l`, `--count-matches`, `--files-without-match`
  and `--json` after `--files`, and for `-c` after `--type-list`
  (`crates/core/flags/lowargs.rs:173-190`).
- **RG-16.0.0-CLI-009.** `--files` MUST list paths without reading their content
  for matches. `--type-list` MUST list type definitions. `--generate` MUST emit
  `man`, `complete-bash`, `complete-zsh`, `complete-fish`,
  `complete-powershell` or `complete-nushell` and exit without searching
  (`crates/core/main.rs:340-381`).
- **RG-16.0.0-CLI-010.** Help, long help and generated documentation are not a
  licence to infer POSIX `grep` compatibility. This release explicitly remains
  non-POSIX (`FAQ.md:980-1040`).

### 2.2 Patterns, positional arguments and standard input

- **RG-16.0.0-INPUT-001.** In search mode with no `-e` or `-f`, the first
  positional argument MUST be the sole pattern and all remaining positionals
  MUST be input paths. Without any such positional argument, parsing MUST fail
  (`crates/core/flags/hiargs.rs:994-1036`).
- **RG-16.0.0-INPUT-002.** When any `-e` or `-f` occurs, every positional
  argument MUST be an input path, including the first. This applies after
  configuration arguments have been prepended.
- **RG-16.0.0-INPUT-003.** Repeated `-e` and `-f` sources MUST form an ordered
  disjunction: a reported line must satisfy at least one pattern. Duplicate
  strings MUST be removed stably before regex construction
  (`crates/core/flags/hiargs.rs:1037-1077`;
  `crates/regex/src/config.rs:164-197`).
- **RG-16.0.0-INPUT-004.** `-f FILE` MUST read one pattern per line, without
  the line terminator. LF and CRLF lines MUST be supported. An empty line is an
  empty pattern and matches every line. Invalid UTF-8 MUST produce an error
  containing the source and line number (`crates/cli/src/pattern.rs:76-157`;
  `crates/core/flags/defs.rs:1989-2036`).
- **RG-16.0.0-INPUT-005.** `-f -` MUST consume patterns from stdin. The same
  stdin stream MUST NOT subsequently be consumed as a path list or searched as
  data. Repeated attempts MUST fail with status 2
  (`crates/core/flags/hiargs.rs:1055-1074,1121-1126`).
- **RG-16.0.0-INPUT-006.** If the resulting disjunction is empty and `-v` is
  absent, the program MUST finish with no matches and status 1 without
  searching. With `-v`, every line is selected and matching is possible
  (`crates/core/flags/hiargs.rs:534-547`). Probes P21 and P22 verify both arms.
- **RG-16.0.0-INPUT-007.** An explicit positional `-` MUST denote stdin. The
  pseudo-path shown to printers is `<stdin>` although normal output usually
  suppresses the path when stdin is the only input
  (`crates/core/haystack.rs:94-138`).
- **RG-16.0.0-INPUT-008.** With no paths, search MUST choose stdin when stdin
  is non-terminal and is a regular file, FIFO or socket on Unix. Windows uses
  disk or pipe detection; other platforms answer false. Otherwise it MUST
  choose `./`. This is a documented heuristic, not a guarantee for every
  launcher (`crates/cli/src/lib.rs:152-250`;
  `crates/core/flags/hiargs.rs:1149-1180`).
- **RG-16.0.0-INPUT-009.** `--files` with no paths MUST use the working
  directory, never implicit stdin. A search whose pattern source already
  consumed stdin MUST also use the working directory if no paths remain.
- **RG-16.0.0-INPUT-010.** If the working directory was inferred, printed
  relative paths MUST have an initial `./` removed. Explicit `./` MUST remain
  visible (`crates/core/flags/hiargs.rs:1081-1097,1183-1186`;
  `crates/core/haystack.rs:81-114`). Probes P23 and P24 distinguish these input
  branches.
- **RG-16.0.0-INPUT-011.** `--in FILE` MUST splice LF/CRLF-delimited paths into
  the path sequence at that option's position. Bytes other than the terminator
  are preserved on Unix and decoded as UTF-8 on Windows. A final unterminated
  record is accepted. NUL in a line MUST fail with advice to use `--in0`
  (`crates/core/flags/defs.rs:3437-3525`;
  `crates/core/flags/hiargs.rs:1188-1276`).
- **RG-16.0.0-INPUT-012.** `--in0 FILE` has the same splicing semantics but
  uses NUL terminators. Both options read the list from stdin when FILE is `-`.
  An input record equal to `-` denotes stdin as searchable data, so its
  single-consumption rule applies.
- **RG-16.0.0-INPUT-013.** If only `--in` or `--in0` list sources are supplied
  and they yield no paths, parsing MUST fail. A non-empty list MUST NOT trigger
  implicit working-directory or stdin selection
  (`crates/core/flags/hiargs.rs:1128-1152`).
- **RG-16.0.0-INPUT-014.** If search cannot match because `-m0` was selected,
  it MUST return status 1 without performing searches
  (`crates/core/flags/hiargs.rs:534-547`; probe P35). `--max-bytes=0` likewise
  examines no bytes.
- **RG-16.0.0-INPUT-015.** Pattern and path interpretation MUST NOT perform
  shell expansion itself. The invoking shell controls aliases, glob expansion,
  quoting, pipelines and redirection. `FAQ.md:757-815` documents alias and
  PowerShell hazards.

## 3. Query language and integral search controls

### 3.1 Regex selection and grammar

- **RG-16.0.0-RE-001.** The default engine MUST be the byte-oriented Rust
  `regex` engine, with multi-line anchors enabled internally, Unicode enabled,
  octal disabled and `.` unable to match the active line terminator by default
  (`crates/core/flags/hiargs.rs:475-531`). The locked dependencies are regex
  1.13.2, regex-automata 0.4.19 and regex-syntax 0.8.12
  (`Cargo.lock:377-405`).
- **RG-16.0.0-RE-002.** The grammar includes literal and escaped characters;
  `.`, bracket classes and class operations; ASCII and Perl classes; Unicode
  properties and scripts; grouping and alternation; greedy and lazy
  repetitions; counted repetitions; `^`, `$`, `\A`, `\z`, `\b` and half-word
  boundaries; named and unnamed captures; and inline `i`, `m`, `s`, `U`, `u`
  and `x` flags. The syntax is Rust regex byte-string syntax, with the custom
  half-boundaries noted in RG-16.0.0-RE-008, not POSIX ERE
  (`crates/core/flags/doc/template.rg.1:62-76`). A conformance implementation
  MUST use the grammar of the locked engine rather than a Perl approximation
  for edge cases.
- **RG-16.0.0-RE-003.** Look-around, backreferences and octal escapes MUST be
  rejected by the default engine. The default finite-automata engine has a
  linear-time search claim in `crates/core/flags/doc/template.rg.1:32-41`.
  That is a complexity property, not a timing measurement.
- **RG-16.0.0-RE-004.** `-P`, `--pcre2` and `--engine=pcre2` MUST select PCRE2
  for every pattern when built with the `pcre2` feature. The grammar then is
  PCRE2's grammar, including look-around and backreferences. The optional
  engine's own version controls syntax details; reference probe P12 used
  PCRE2 10.45 (`crates/core/flags/hiargs.rs:422-472`).
- **RG-16.0.0-RE-005.** `--engine=auto` MUST try the Rust engine first and use
  PCRE2 only if Rust compilation fails. If both fail, the diagnostic MUST
  include both errors. Earlier `--engine`, `-P` and deprecated
  `--auto-hybrid-regex` selections override one another in argument order
  (`crates/core/flags/hiargs.rs:386-419`;
  `crates/core/flags/defs.rs:1693-1749`).
- **RG-16.0.0-RE-006.** On a build without PCRE2, requesting it explicitly MUST
  error, and `--engine=auto` MUST NOT silently treat it as available.
- **RG-16.0.0-RE-007.** `-F` MUST escape every pattern as a literal after
  pattern-file processing, while retaining disjunction, case and boundary
  options. `--no-fixed-strings` restores regex interpretation.
- **RG-16.0.0-RE-008.** `-w` MUST wrap each expression in
  `\b{start-half}(?:PATTERN)\b{end-half}` semantics. These half-boundaries do
  not require an adjacent word character: conceptually the left is
  `\W|\A`, the right `\W|\z`. `-x` MUST require the whole line. The last of
  `-w` and `-x` wins (`crates/core/flags/defs.rs:4019-4046,7889-7947`).
- **RG-16.0.0-RE-009.** Case-sensitive matching is the default. `-i` enables
  Unicode case-insensitive matching, `-s` restores sensitivity, and `-S`
  enables smart case globally. Smart case is insensitive only when an analysis
  finds a literal, no uppercase literal character, and lowercase literals in
  the pattern (`crates/regex/src/config.rs:82-92`;
  `crates/core/flags/defs.rs:3259-3290,6511-6548`). The last case option wins.
- **RG-16.0.0-RE-010.** `-v` MUST select non-matching lines rather than
  matching lines. `--no-invert-match` restores ordinary selection. With
  `--stats`, `matched lines` is the number of selected lines, and `matches` is the
  number of matches that the second search below finds in them, usually 0 with
  `-v`. With `-c`, `--count-matches`, `-l`, `--files-without-match` or `-q`,
  `matches` gets at least 1 for each selected line or block
  (`crates/printer/src/summary.rs:642-686`). In a block
  search (RG-16.0.0-RE-019), `-v` continues after the last line of each match.
  A match that begins on that line is not found, so `-v` selects its later
  lines (`crates/searcher/src/searcher/glue.rs:260-297`). The first search only
  selects lines. The number of matches, columns, colours, `-o`, `-r`, `--vimgrep`
  and JSON submatches come from a second search of each selected line or block.
  In a block search, the second search sees the bytes around the line or block.
  After a match, the first search does not see the bytes before the place where it
  goes on. The two searches can therefore disagree, for example with lookbehind,
  `\A` or `\G`. The second search can then find matches on a selected line of
  `-v`, and these outputs report them. With `-v`, the second search of a context
  line sees that line alone (`crates/printer/src/standard.rs:802-822`;
  `crates/searcher/src/searcher/glue.rs:327-331`;
  `crates/printer/src/util.rs:510-582`).
- **RG-16.0.0-RE-011.** Outside multiline mode the default engine MUST prevent
  a match crossing the active line terminator. An explicit `\n` therefore
  produces a syntax error with a multiline suggestion. PCRE2 instead searches
  line by line and a literal newline pattern simply finds no match
  (`crates/core/flags/defs.rs:4488-4557,5694-5748`; probe P11).
- **RG-16.0.0-RE-012.** PCRE2 MUST be selected with `multi_line(true)` in the
  matcher wrapper so anchors are interpreted per line. Its own backtracking
  semantics and resource behaviour apply. No default-engine linear-time claim
  transfers to PCRE2.
- **RG-16.0.0-RE-013.** Empty matches MUST become JSON submatches, and without
  `-U` they MUST become `-o` output records. `-o 'x*'` on the line `ab` prints
  three empty records, one for each position including the end of the line, and
  `--count-matches` counts them. An empty match directly after another match is
  not reported: `x*` has one match on the line `x`. The option help says "non-empty" and is wrong
  here. `-o` leaves out the empty matches of a block (RG-16.0.0-RE-019), but
  JSON and `--count-matches` report them and the exit status is 0:
  `-Uo '(?m)^'` prints nothing and `-U -P -o 'x*'` prints no empty
  record. `-Uo 'x*'` is not a block search and prints the empty records. A
  context line of `-v` is not part of a block, so `-o` prints its empty matches.
  An empty match after the last line terminator of the input is no match in any
  output: `-U '\z'` exits with 1 on `ab` with a final LF. When the input has no
  final terminator, an empty match at its end selects the last line but is not
  reported. If the line or block has no other match, `--count-matches` still
  counts 1 and `-o` prints the whole line: `-o '$'` prints `ab`
  (`crates/core/flags/defs.rs:5501-5532`;
  `crates/printer/src/standard.rs:707-744,937-952`;
  `crates/printer/src/summary.rs:642-686`;
  `crates/searcher/src/searcher/glue.rs:299-307`; RG-16.0.0-LIM-005).

### 3.2 Unicode, line terminators and multiline

- **RG-16.0.0-RE-014.** Unicode mode MUST be enabled by default independently
  of process locale. In the default engine, Unicode-aware matches do not match
  through invalid UTF-8, but ASCII portions of arbitrary input remain
  searchable (`GUIDE.md:629-711`; `FAQ.md:1004-1020`).
- **RG-16.0.0-RE-015.** `--no-unicode` MUST disable Unicode in both engines;
  `--unicode` restores it. The deprecated `--no-pcre2-unicode` and
  `--pcre2-unicode` aliases map to the same global setting. Inline `(?-u:...)`
  controls a region in the default engine (`crates/core/flags/defs.rs:5150-5174`).
- **RG-16.0.0-RE-016.** With PCRE2 UTF/UCP enabled, an invalid UTF-8 byte MUST
  NOT match anything, and it MUST NOT be an error: `-P 'a.b'` does not match
  `a\xffb`, while `-P 'b'` matches the same line and prints the original bytes.
  `--encoding=none` gives the same results. U+FFFD replaces invalid input only
  when the input is decoded before the search (RG-16.0.0-ENC-001). That happens
  when an encoding is named, for example `--encoding=utf-8`, and when a byte
  order mark selects UTF-16 automatically. With `--no-unicode`, `.` matches
  the byte. The text at `FAQ.md:522-542,628-652` describes an older design.
- **RG-16.0.0-RE-017.** The default line terminator is LF. `--crlf` selects
  CRLF, including `$` before the optional CR. In non-multiline default-engine
  mode `\r` is removed from `.`. `--no-crlf` restores LF
  (`crates/core/flags/defs.rs:1388-1422`;
  `crates/core/flags/hiargs.rs:497-515,731-769`). Probes P13 and P14 show the
  observable difference without transforming file bytes.
- **RG-16.0.0-RE-018.** `--null-data` MUST select NUL instead of LF, imply
  text mode, and override CRLF. A later `--crlf` restores CRLF and clears
  null-data. NUL record output retains its terminator
  (`crates/core/flags/defs.rs:5376-5439`; probe P37).
- **RG-16.0.0-RE-019.** `-U` MUST permit matches to span line terminators and
  place no fixed line-count limit on a match. `--multiline-dotall` additionally
  enables `.` to match terminators, but has no effect without `-U`; inline
  `(?s)` remains effective. The default remains non-dotall
  (`crates/core/flags/defs.rs:4488-4621`; probes P15-P17). A `-U` search is a
  block search unless the engine rules out the terminator byte, which is LF, or
  NUL with `--null-data`. Every other `-U` search works line by line. PCRE2
  rules out no byte, so it always makes a block search. The default engine rules
  out each byte that is in no literal and no class of the parsed pattern. A part
  that can never match counts too: `x|\b\B\n` makes a block search. `^`, `$`,
  `\A` and `\z`, also those that `-x` adds, count as LF. In a block search
  without `-v`, matches on the same line or on adjacent lines form one block.
  With `-v`, each selected line stands alone
  (`crates/searcher/src/searcher/mod.rs:950-969`;
  `crates/regex/src/non_matching.rs:9-81`;
  `crates/searcher/src/searcher/glue.rs:208-297`).
- **RG-16.0.0-RE-020.** Multiline output MUST identify the first line of each
  match and print every participating line with match separators. Context MUST
  include lines outside that span using context separators. `--vimgrep` prints
  only the first line for each multiline match
  (`tests/multiline.rs:45-121`).
- **RG-16.0.0-RE-021.** `-U,M` still counts one multiline match once, as does a
  line containing several matches. `--stop-on-nonmatch` and `-U` MUST mutually
  disable each other in argument order (`crates/core/flags/defs.rs:4240-4298,
  4492-4557,6943-6996`).
- **RG-16.0.0-RE-022.** `--stop-on-nonmatch` MUST read until the first
  non-matching line after a match, then stop that file. It MUST NOT stop on
  leading non-matching lines (probe P20).
- **RG-16.0.0-RE-023.** `-m NUM` MUST cap reported matching lines per input.
  Context can still carry additional matches. `-m0` selects the no-search fast
  path described in RG-16.0.0-INPUT-014.
- **RG-16.0.0-RE-024.** `--max-bytes NUM` MUST limit bytes examined per file or
  stream without affecting discovery. The active buffer MAY include enough of
  a partial final line to complete reporting. Tests establish the 64/63-byte
  boundary exactly in `tests/max_bytes.rs:4-49`; implementers MUST test decoded
  and transformed input separately rather than assuming original-file units.
- **RG-16.0.0-RE-025.** Binary detection MUST be enabled by default only for
  implicitly discovered files: stop when NUL is seen. Explicit files and stdin
  search-and-suppress: convert NUL to a terminator and stop when a match has
  been found or EOF reached, warning instead of printing binary match content
  (`crates/core/flags/hiargs.rs:1300-1341`; `GUIDE.md:714-781`; probe P41).
- **RG-16.0.0-RE-026.** `--binary` MUST select search-and-suppress for implicit
  files. Three `-u` occurrences select it as an aggregate. `-a` MUST disable
  binary filtering and permit binary output; `--no-binary` and `--no-text`
  restore automatic mode. The last conflicting setting wins.
- **RG-16.0.0-RE-027.** The default engine MUST reject a regex that necessarily
  matches NUL while binary detection is active, with advice to use `-a`.
  Null-data mode disables that ban, but NUL is then the line terminator, so a
  literal `\x00` is rejected with advice to use `-U`. PCRE2 has neither check:
  `-P '\x00'` and `-P --null-data '\x00'` find nothing and exit 1 without a
  message. With `-a` or with `--null-data -U`, both engines match
  (`crates/core/flags/hiargs.rs:522-529,1595-1658`).

### 3.3 Encoding

- **RG-16.0.0-ENC-001.** The default `-E auto` MUST sniff UTF-8 and UTF-16 BOMs
  per input. Other content is treated as ASCII-compatible bytes; no general
  charset detector is applied (`crates/core/flags/defs.rs:1584-1652`).
- **RG-16.0.0-ENC-002.** A named encoding MUST be interpreted by the Encoding
  Standard labels accepted by encoding_rs 0.8.44. All inputs use that encoding
  unless a BOM overrides it. Invalid code units become U+FFFD during decoding
  (`GUIDE.md:643-680`; `Cargo.lock:110-111`).
- **RG-16.0.0-ENC-003.** `-E none` MUST disable BOM sniffing and all decoding.
  `--no-encoding` restores automatic mode. Unknown labels MUST fail with
  status 2.
- **RG-16.0.0-ENC-004.** Search is performed on decoded bytes when decoding is
  active. Printed matches are decoded UTF-8; byte offsets are in transformed
  data, not original file units. The same applies to `--pre` and decompression
  (`crates/core/flags/defs.rs:584-615`).
- **RG-16.0.0-ENC-005.** Paths and contents outside JSON are emitted as bytes,
  not recoded according to the user's locale. Terminal colour escaping does
  not change text encoding. JSON invalid-UTF-8 handling is specified separately.

## 4. Traversal, filesystem and filtering

### 4.1 Root selection and recursive semantics

- **RG-16.0.0-TRAV-001.** Every positional path after pattern extraction MUST
  become a traversal root in its relative order to `--in` and `--in0` records.
  A directory is recursive by default; no recursive flag is required.
- **RG-16.0.0-TRAV-002.** An explicit non-directory path MUST be searched even
  if hidden, ignored, a symlink to a file, or binary. Shell-expanded file paths
  are also explicit. This exception does not override a type filter's final
  file selection logic within traversal internals where the root itself is
  yielded; direct explicit files are accepted by the haystack layer
  (`crates/core/haystack.rs:44-79,121-159`; probe P05).
- **RG-16.0.0-TRAV-003.** Discovered entries MUST be regular files before they
  are searched. FIFOs, sockets and block devices discovered through traversal
  are skipped, with debug detail. An explicit `-` is the stream exception.
- **RG-16.0.0-TRAV-004.** Symlinks MUST NOT be followed by default during
  recursive descent. `-L` follows links, detects loops and reports broken
  links. An explicit file symlink is followed even without `-L`
  (`crates/ignore/src/walk.rs:614-650`; probes P26-P27).
- **RG-16.0.0-TRAV-005.** `-d NUM` and `--maxdepth NUM` MUST limit descent NUM
  levels beyond each supplied root. Zero searches only the roots themselves,
  so a directory root yields no files; one searches direct children
  (`crates/core/flags/defs.rs:4300-4343`; probe P25).
- **RG-16.0.0-TRAV-006.** `--max-filesize` MUST skip discovered non-directories
  strictly larger than the configured number of bytes. `K`, `M` and `G` are
  binary multiples 1024, 1024 squared and 1024 cubed
  (`crates/core/flags/defs.rs:4368-4404`;
  `crates/ignore/src/walk.rs:499-508`). An explicit file bypasses this filter:
  the real `--max-filesize=0 needle plain.txt` probe searched both matching
  lines and exited 0.
- **RG-16.0.0-TRAV-007.** `--one-file-system` MUST apply a same-filesystem
  boundary separately to each root. It does not compare different roots with
  one another. Unsupported platforms yield traversal errors
  (`crates/ignore/src/walk.rs:1026-1037`).
- **RG-16.0.0-TRAV-008.** Search traversal MUST skip a filesystem entry that
  corresponds to the stdout destination. `--files` and other non-search modes
  do not apply this skip. The intended case is recursive output redirected to
  a file below the search root (`crates/ignore/src/walk.rs:1039-1057`;
  `crates/core/flags/hiargs.rs:908-925`).
- **RG-16.0.0-TRAV-009.** Ignore files and matchers are loaded during a walk;
  the implementation does not promise to observe changes made while the same
  walk is in progress. `crates/ignore/src/walk.rs:668-696` documents the
  corresponding matcher cache.
- **RG-16.0.0-TRAV-010.** Equal paths or duplicate roots are not required to
  be globally de-duplicated by this CLI layer. Conformance tests MUST provide
  ordered inputs or a sort mode and MUST NOT assume set semantics.

### 4.2 Hidden and ignore hierarchy

- **RG-16.0.0-IGN-001.** Recursive filtering MUST process explicit overrides
  first, ignore files second, type filters third, hidden filtering fourth,
  maximum size fifth, and yield surviving files last. A file whitelisted by an
  override skips the ignore, type and hidden filters, and only the size limit
  still applies. A file whitelisted by an ignore file skips the hidden filter,
  but the type filter and the size limit still apply
  (`crates/ignore/src/walk.rs:476-508`).
- **RG-16.0.0-IGN-002.** Hidden names begin with `.`. Windows hidden attributes
  are also honoured. A hidden path explicitly supplied or whitelisted in an
  ignore file MUST be searched where the remaining filters permit it. `-.`
  exposes `.git` too; `--no-ignore-vcs` is not a `.git` exclusion mechanism
  (`crates/core/flags/defs.rs:2881-2919`).
- **RG-16.0.0-IGN-003.** Ignore precedence, lowest to highest, MUST be:
  repeated `--ignore-file` sources (earlier lower than later); global
  gitignore; `.git/info/exclude`; `.gitignore`; `.ignore`; `.rgignore`.
  More deeply nested files outrank less nested files within one class
  (`crates/core/flags/doc/template.rg.1:202-225`;
  `crates/ignore/src/walk.rs:482-495`).
- **RG-16.0.0-IGN-004.** Parent-directory ignore files MUST be considered by
  default. `--no-ignore-parent` disables parent rules. Git rules stop at the
  repository boundary by default; `--no-ignore-vcs` also suppresses parent
  source-control rules.
- **RG-16.0.0-IGN-005.** Gitignore, local exclude and global git rules MUST
  normally require an observed repository. `--no-require-git` applies them
  without that marker; `.ignore` and `.rgignore` never require Git
  (`crates/core/flags/defs.rs:5198-5229`).
- **RG-16.0.0-IGN-006.** A leading `!` in an ignore file negates exclusion.
  Later matching rules within one file take precedence. Directory exclusion
  prevents descending into that directory, subject to explicitly whitelisted
  traversal handled by the ignore engine.
- **RG-16.0.0-IGN-007.** Ignore-file patterns MUST follow gitignore anchoring,
  `/`, `**`, `*`, `?`, character classes and trailing-space processing. A
  literal leading `!` or `#` can be escaped with backslash. Unclosed classes
  are accepted literally in ignore files. UTF-8 BOM is ignored. Invalid lines
  are diagnosed while remaining valid rules continue
  (`crates/ignore/src/gitignore.rs:90-118,615-633`;
  `CHANGELOG.md:43-44,203-205`).
- **RG-16.0.0-IGN-008.** Brace alternatives such as `{a,b}`, including nested
  braces, are supported as a ripgrep extension in ignore files, although Git
  itself does not support them. Empty alternatives are unsupported
  (`crates/core/flags/defs.rs:2518-2572`).
- **RG-16.0.0-IGN-009.** `-g`, `-G` and `--iglob` MUST use the same base glob
  engine but invert ignore-file negation: affirmative globs are includes and
  `!GLOB` or `-G GLOB` excludes. Later command-line globs override earlier
  ones. If any include exists, an unmatched file is excluded; unmatched
  directories remain traversable (`crates/ignore/src/overrides.rs:79-160`;
  `GUIDE.md:306-318`; probe P04).
- **RG-16.0.0-IGN-010.** Overrides MUST outrank ignore files. Command-line
  globs are interpreted relative to the original working directory; ignore
  files are interpreted relative to their own directories.
- **RG-16.0.0-IGN-011.** `-g foo` does not mean the directory subtree
  `foo/`; use `foo/**` to include descendants. `--iglob` is case-insensitive.
  `--glob-case-insensitive` applies case folding to all `-g` and `-G` globs,
  while `-g`/`--iglob` argument-group order remains important to compiled
  matcher construction (`crates/core/flags/hiargs.rs:1386-1409`).
- **RG-16.0.0-IGN-012.** `--ignore-file PATH` reads extra rules relative to
  the current working directory and may repeat. `--ignore-file-case-insensitive`
  folds the patterns of discovered ignore files, such as `.ignore` and
  `.gitignore`, independently of override case options. It does not fold the
  patterns of a file named with `--ignore-file` (RG-16.0.0-LIM-005).
- **RG-16.0.0-IGN-013.** `--no-ignore` MUST disable dot ignores, parent ignores,
  VCS ignores, local excludes and global ignores, but NOT explicit
  `--ignore-file`. `--no-ignore-files` disables all `--ignore-file` arguments
  including later ones (`crates/core/flags/defs.rs:4687-4878`).
- **RG-16.0.0-IGN-014.** Individual `--no-ignore-dot`, `--no-ignore-exclude`,
  `--no-ignore-global`, `--no-ignore-parent`, `--no-ignore-vcs` options have
  their corresponding affirmative names. Their combination logic is visible
  in `crates/core/flags/hiargs.rs:896-939`.
- **RG-16.0.0-IGN-015.** One `-u` is equivalent to `--no-ignore`; two add
  `--hidden`; three add `--binary`. Further `-u` occurrences add no additional
  documented layer. Symlinks still need `-L`, raw binary output still needs
  `-a` (`crates/core/flags/defs.rs:7582-7620`).
- **RG-16.0.0-IGN-016.** Global ignores MUST discover `core.excludesFile` in
  `GIT_CONFIG_GLOBAL`, then `$HOME/.gitconfig`, then XDG Git config, then the
  selected system config. `GIT_CONFIG_SYSTEM` replaces `/etc/gitconfig`. If
  none supplies a value, use `$XDG_CONFIG_HOME/git/ignore`, defaulting to
  `$HOME/.config/git/ignore`. Only leading `~` and `~/` expand, not `~user`
  (`crates/ignore/src/gitignore.rs:636-760`). This parser is intentionally
  heuristic and is not a full Git configuration implementation.
- **RG-16.0.0-IGN-017.** Ignore-file parsing errors use ignore diagnostics and
  do not themselves set the fatal error flag. They are suppressed by
  `--no-ignore-messages`, and also by `--no-messages`
  (`crates/core/messages.rs:76-145`).

### 4.3 File types

- **RG-16.0.0-TYPE-001.** Type names MUST contain only Unicode letters or
  numbers. `--type-add 'NAME:GLOB'` adds one glob; `NAME:include:a,b` imports
  previously defined type globs. `--type-clear NAME` empties that definition;
  subsequent additions can repopulate it. Changes are ordered and
  invocation-local (`crates/core/flags/hiargs.rs:1343-1364`;
  `crates/ignore/src/types.rs:87-95,163-181`).
- **RG-16.0.0-TYPE-002.** `-t` selects a type and `-T` excludes one. With at
  least one positive selection, an unmatched file is excluded. Later matching
  selections outrank earlier ones. Type filtering has lower precedence than
  globs and ignore rules; it does not filter directories.
- **RG-16.0.0-TYPE-003.** `-tall` selects every current type, producing a
  whitelist of recognised files. `-Tall` negates every type, producing a
  blacklist of only unrecognised files. Custom definitions participate.
- **RG-16.0.0-TYPE-004.** Undefined selected or negated types MUST fail when
  the matcher is built. A malformed definition or type name MUST likewise fail
  before searching. A malformed glob fails only when `-t` or `-T` selects its
  type (`all` selects every type). Otherwise `--type-add 'foo:['` is accepted
  without a message. See `crates/ignore/src/types.rs:220-588`.
- **RG-16.0.0-TYPE-005.** `--type-list` MUST emit types lexicographically by
  name as `NAME: GLOB, GLOB`, including additions and clears, and exit 0 when
  non-empty and 1 when empty (`crates/core/main.rs:340-360`;
  `crates/ignore/src/types.rs:163-181`). The built-in set has 231 entries in
  the reference executable, measured in section 14.
- **RG-16.0.0-TYPE-006.** The machine-readable-enough listing is line-oriented
  but is not escaped as JSON or NUL-delimited by `-0`; parsers MUST account for
  the literal `: ` delimiter and comma-space list.
- **RG-16.0.0-TYPE-007.** The complete built-in mapping for this source release
  is normative data from `crates/ignore/src/default_types.rs:1-393`. Its
  comments permit changes in other releases. Section 14 fixes the reference
  snapshot's count and content hash for conformance fixtures.

## 5. Search processing, preprocessors and compression

- **RG-16.0.0-PROC-001.** `--pre COMMAND` MUST execute one program directly,
  with the searched path as its only argument and that file opened as the
  program's stdin. Stdout is searched while the original path labels results.
  It MUST NOT invoke a shell or split COMMAND into arguments
  (`crates/core/search.rs:87-129,296-325`; `GUIDE.md:824-855`).
- **RG-16.0.0-PROC-002.** Empty COMMAND or `--no-pre` disables preprocessing.
  Preprocessing MUST NOT run for stdin. Its spawn and child-exit errors MUST
  become search errors for that file, with captured child stderr where
  available.
- **RG-16.0.0-PROC-003.** With no `--pre-glob`, every non-stdin file is passed
  to the preprocessor. With globs, only paths with a non-ignored override match
  are preprocessed; non-matching files are read directly
  (`crates/core/search.rs:276-294`). `--pre-glob` has no effect without `--pre`.
- **RG-16.0.0-PROC-004.** `--pre` and `-z` MUST disable one another when
  affirmatively selected, in argument order. Disabling `-z` later does not
  restore the previously cleared preprocessor
  (`crates/core/flags/defs.rs:5815-5908,6429-6477`).
- **RG-16.0.0-PROC-005.** `-z` MUST support gzip, bzip2, xz, LZMA, LZ4,
  Brotli, Zstd and Unix compress via external commands. No tar or other archive
  tree traversal is implied. The exact suffix/magic/program/argument table is
  below, from `crates/cli/src/decompress.rs:596-644`.

| Format and suffixes | Prefix magic, if reliable | Command |
|---|---|---|
| gzip: `*.gz`, `*.tgz` | `1F 8B` | `gzip -d -c --` |
| bzip2: `*.bz2`, `*.tbz2` | `42 5A 68` (`BZh`) | `bzip2 -d -c --` |
| xz: `*.xz`, `*.txz` | `FD 37 7A 58 5A 00` | `xz -d -c --` |
| LZ4: `*.lz4` | `04 22 4D 18` | `lz4 -d -c --` |
| LZMA: `*.lzma` | none | `xz --format=lzma -d -c --` |
| Brotli: `*.br` | none | `brotli -d -c --` |
| Zstd: `*.zst`, `*.zstd` | `28 B5 2F FD` | `zstd -q -d -c --` |
| compress: `*.Z` | `1F 9D` | `uncompress -c --` |

- **RG-16.0.0-PROC-006.** Magic sniffing MUST permit recognised compressed
  content with an unrecognised suffix; subsequent search MUST retain the
  original filename for labels, statistics and displayed offsets
  (`crates/core/search.rs:343-373`; probe P28).
- **RG-16.0.0-PROC-007.** Unsupported or unrecognised files MUST pass through
  unchanged. If a required executable cannot be resolved or spawned, default
  behaviour falls back to readable uncompressed bytes without an ordinary
  error; failure of a running decompressor is an input error
  (`crates/cli/src/decompress.rs:300-318,359-385`).
- **RG-16.0.0-PROC-008.** Input to preprocessors and decompressors MUST be
  streamed. Byte offsets, actual matches and encoding detection apply to
  transformed output, not necessarily original compressed bytes. Multiline
  transforms can require buffering the full transformed input.
- **RG-16.0.0-PROC-009.** Child stderr is drained asynchronously to avoid pipe
  deadlock but can be held on the heap. Non-zero child status on close MUST be
  surfaced unless an earlier search error takes precedence
  (`crates/core/search.rs:52-85,304-325`;
  `crates/cli/src/decompress.rs:472-493`).
- **RG-16.0.0-PROC-010.** Program execution is privileged behaviour: the user
  MUST be considered to have trusted configuration, `PATH`, the preprocessor
  and installed decompressors. An implementation MUST NOT describe searches
  of an untrusted directory as sandboxed.
- **RG-16.0.0-PROC-011.** No option supplies shell metacharacter escaping for
  `--pre`, because no shell is involved. Direct argv passing avoids shell
  injection through filenames, but the helper itself may deliberately execute
  arbitrary code. `--` protects helper option parsing for fixed decompressor
  arguments.
- **RG-16.0.0-PROC-012.** On Windows, binaries are resolved through `PATH`
  before launching to avoid the implicit current-directory search of
  `CreateProcess`. A relative component deliberately present in `PATH` remains
  trusted. On non-Windows this resolution is a no-op
  (`crates/cli/src/decompress.rs:506-593`).
- **RG-16.0.0-PROC-013.** `--hostname-bin COMMAND` MUST run with no arguments
  and null stdin, trim leading/trailing whitespace from stdout and use it as
  `{host}`. Resolution, spawn/read failure or empty output falls back to the
  platform hostname with debug logging. Hostname acquisition occurs while
  constructing output configuration, even when default hyperlinks are disabled
  (`crates/core/flags/hiargs.rs:1448-1568`).

## 6. Standard and summary output

### 6.1 Selection, fields and matching modes

In these formats, `path` is optional, `line` and `column` are optional,
`FSmatch` defaults to `:`, `FScontext` defaults to `-`, and terminator is the
active record terminator. `path:line:column:text` therefore describes the
usual non-heading match rather than a promise that every field is enabled.

- **RG-16.0.0-OUT-001.** Standard output MUST emit selected lines with their
  original terminator. In non-multiline searches a line is emitted once despite
  multiple matches. Non-matching lines are omitted except for context or
  passthru.
- **RG-16.0.0-OUT-002.** When multiple paths are searched, a path is shown by
  default. For exactly one explicit non-directory path or only stdin it is
  hidden. `-H` and `-I` override this independently of TTY state
  (`crates/core/flags/hiargs.rs:193-196`).
- **RG-16.0.0-OUT-003.** Line numbers are one-based. They default on for
  standard output to a TTY except stdin-only input, for JSON and for column or
  vimgrep requirements. `-n` forces them; `-N` suppresses them; explicit last
  selection wins (`crates/core/flags/hiargs.rs:215-237`).
- **RG-16.0.0-OUT-004.** A column is a zero-based byte offset plus one, not
  a Unicode scalar, grapheme or terminal-cell count. An ordinary line gets the
  column of its first match. `-o` and `--vimgrep` give each match its own column.
  In a block search (RG-16.0.0-RE-019), every line of a block gets the column of
  the first match in the block. With `-o`, each match gets its own column, which
  counts from the start of the block, and its later lines repeat it. With
  `--vimgrep` the column counts from the start of the line where the match
  begins. A record has a column field only when the second search
  (RG-16.0.0-RE-010) finds a match in its line or block. That search does not run
  for a context line without `-v`. It usually finds nothing in a selected line of
  `-v`. `--column`
  implies line numbering; vimgrep implies both unless specifically disabled
  (`crates/printer/src/standard.rs:802-822`, `937-1179`).
- **RG-16.0.0-OUT-005.** `-b` prints a zero-based byte offset before each
  output line; with `-o` it denotes the matched text itself. Offsets refer to
  decoded, preprocessed or decompressed bytes when such transforms occur
  (`crates/core/flags/defs.rs:584-615`).
- **RG-16.0.0-OUT-006.** Without headings each matching line uses
  `FSmatch` between path, line, column and content. Context lines use
  `FScontext`. Both separators accept unescaped `\xHH`, `\t` and related byte
  escapes, can be empty and must originate in valid UTF-8 arguments
  (`crates/core/flags/lowargs.rs:548-614`).
- **RG-16.0.0-OUT-007.** Headings print a path once above its match cluster.
  They default on only for standard output to a TTY, default off for vimgrep,
  and can be forced with `--heading` or `--no-heading`. Heading mode separates
  files with a blank line where prior output exists
  (`crates/core/flags/hiargs.rs:164-213`).
- **RG-16.0.0-OUT-008.** `-C N` sets both contexts. `-A N` and `-B N` partially
  override their respective direction regardless of argument order, including
  `-A2 -C1` producing after 2 and before 1 (`crates/core/flags/lowargs.rs:429-467`).
- **RG-16.0.0-OUT-009.** `--passthru` (`--passthrough`) emits every line as
  matching or context-like output. It overrides all limited context settings.
  A subsequent `-A`, `-B` or `-C` leaves passthru and enables finite context
  (`crates/core/flags/defs.rs:5641-5692`).
- **RG-16.0.0-OUT-010.** Non-contiguous chunks are separated by `--` by default.
  `--context-separator TEXT` changes it. Empty text still emits a line break;
  `--no-context-separator` removes the separator record entirely. Adjacent
  context ranges coalesce (`crates/core/flags/defs.rs:1144-1176`;
  `tests/feature.rs:1145-1192`).
- **RG-16.0.0-OUT-011.** `-o` emits each matched substring on its own output
  line, with line/column/offset metadata for that match. Without `-U` this
  includes empty matches (RG-16.0.0-RE-013). Multiline matches can therefore generate several numbered output records
  (`tests/multiline.rs:45-64`).
- **RG-16.0.0-OUT-012.** `--vimgrep` emits `path:line:column:whole-line` for
  each match. With `-N` the line field disappears; with `--no-column` the
  column field disappears. Multiple matches repeat the whole line; multiline
  matches only print their first line. Output can be quadratic in input length
  and parallel per-file buffering can be large
  (`crates/core/flags/defs.rs:7722-7763`; `tests/misc.rs:890-927`; probe P08).
- **RG-16.0.0-OUT-013.** `-c` counts selected lines. `--count-matches` counts
  individual matches. Without `-U` and in a `-U` search that is
  not a block search (RG-16.0.0-RE-019), `-c` counts a line with several matches
  once. In a block search, `-c` adds the matches that the second search
  (RG-16.0.0-RE-010) finds in each block, or with `-v` in each selected line, and
  at least 1 for each. With `-v` this is the number of selected lines when the
  second search finds at most one match in each of them
  (`crates/core/flags/defs.rs:1253-1361`; `crates/printer/src/summary.rs:642-686`).
- **RG-16.0.0-OUT-014.** `-c -o` becomes count-matches. `-v --count-matches`
  becomes `-v -c` (RG-16.0.0-OUT-013). The last of explicit `-c` and
  `--count-matches` otherwise wins (`crates/core/flags/hiargs.rs:129-144`).
- **RG-16.0.0-OUT-015.** Summary paths and counts appear only for nonempty
  counts by default. `--include-zero` emits `0` for every searched file in both
  count modes. With one file, only its count is shown unless `-H` requests a
  path (`crates/printer/src/summary.rs:285-295,297-304`; probes P06-P07).
- **RG-16.0.0-OUT-016.** `-l` emits only paths with a match;
  `--files-without-match` emits paths with zero matches. Each path-list record
  is newline-terminated unless `-0`. These modes suppress ordinary match text.
- **RG-16.0.0-OUT-017.** Counts and `-l` can differ on binary input: counts may
  read to a later NUL that `-l` need not reach. `--binary` removes that early
  exit imbalance without making content printable as raw binary
  (`crates/core/flags/defs.rs:1253-1298,2180-2257`).
- **RG-16.0.0-OUT-018.** `-q` selects quiet summary handling for all current
  output modes. It suppresses normal results, uses existence for exit status,
  and ordinarily stops globally after the first relevant match. With
  `--files`, it stops after the first accepted file. Probe P34 covers its
  special status interaction (`crates/core/main.rs:107-154,164-240`).
- **RG-16.0.0-OUT-019.** With `--stats`, quiet mode MUST NOT terminate early:
  statistics themselves are output and the entire search proceeds. This is an
  implemented exception to the absolute wording of the quiet help text
  (`crates/core/flags/hiargs.rs:170-171,689-708`; probe in section 13).
- **RG-16.0.0-OUT-020.** `--files` emits each path that would be read, not a
  match result. It applies all traversal filters but does not inspect file
  bytes, invoke `--pre`, or decompress. It exits 0 if at least one path was
  yielded, else 1 (`crates/core/main.rs:243-337`).
- **RG-16.0.0-OUT-021.** `--trim` removes leading ASCII whitespace from every
  printed content line. It affects subsequent presentation such as previews,
  not the bytes searched or reported match offsets
  (`crates/core/flags/defs.rs:7192-7215`; `tests/feature.rs:653-742`).
- **RG-16.0.0-OUT-022.** `-0` changes every path termination to NUL in normal,
  summary and file-list output. It does not change match/data separators;
  combine `--null-data` when input records are also NUL-delimited
  (`crates/core/flags/hiargs.rs:170,563-574`; probe P36).
- **RG-16.0.0-OUT-023.** Field escaping is applied only for separators that
  explicitly support escapes. `--path-separator` supports escapes, accepts
  exactly one resulting byte, and empty restores the native separator. An
  unescaped non-native string longer than one byte MUST error
  (`crates/core/flags/defs.rs:5548-5598`).
- **RG-16.0.0-OUT-024.** When a terminal is the output, control characters in
  printed paths are replaced by U+FFFD to avoid terminal injection. Paths sent
  to a non-terminal remain byte-oriented. When stderr is a terminal, the same
  protection covers the path prefix of an error message only. The text after
  the prefix is not protected: the message for an explicit path that does not
  exist repeats that path with its raw bytes (`crates/core/messages.rs:148-197`;
  `crates/printer/src/standard.rs` path configuration at `351-363`).
- **RG-16.0.0-OUT-025.** Normal search output does not promise newline
  normalisation. CRLF input retains CRLF, NUL records retain NUL, and
  replacements do not silently consume the terminator (probes P14-P17,P37).

### 6.2 Long lines, replacement and statistics

- **RG-16.0.0-OUT-026.** `-M NUM` suppresses presentation of lines longer than
  NUM bytes, not the search itself or their match counts. The length includes
  the line terminator: `abcd` plus LF is suppressed at `-M4`, and `abcd` at the
  end of a file without LF is not. Zero restores no limit. Too-long
  matching lines with known matches use `[Omitted long line with N matches]`;
  without that information or with `-o` use `[Omitted long matching line]`;
  context uses
  `[Omitted long context line]` (`crates/printer/src/standard.rs:1299-1360`;
  probe P18).
- **RG-16.0.0-OUT-027.** `--max-columns-preview` emits the permitted prefix and
  ` [... omitted end of long line]`, or a ` [... N more match(es)]` suffix when
  known additional matches were omitted. The decision to shorten counts bytes
  (OUT-026), but the prefix holds up to NUM grapheme clusters, so it can be
  longer than NUM bytes. `-M3` prints three `é` characters. The suffix also
  appears when the prefix holds the whole line. It has no effect without `-M`
  (`crates/printer/src/standard.rs:1306-1336`; probe P19).
- **RG-16.0.0-OUT-028.** `-r TEXT` replaces each match only in output and MUST
  never modify a searched file. `$0` is the whole match, numbered and named
  captures are accepted, `${1}a` disambiguates, unknown captures expand empty,
  and `$$` is literal `$` (`crates/core/flags/defs.rs:6335-6403`; probe P09).
- **RG-16.0.0-OUT-029.** Replacement operates with `-o`, vimgrep and multiline.
  With `-r`, the columns of `--column`, also with `-o`, and of `--vimgrep` count
  in the replaced text, not in the searched text.
  In JSON, `lines` and submatch `match` retain original data while each
  submatch gains a `replacement` data object
  (`crates/printer/src/jsont.rs:136-159`; `tests/json.rs:401-450`).
- **RG-16.0.0-OUT-030.** `--stats` adds aggregate output after standard or
  summary results. Non-search `--files` does not collect stats; JSON always
  enables them. Contrary to option help, `-l` and `--files-without-match`
  also print stats after their path lists. The text includes matches, matched
  lines, searches with matches, searches, bytes printed and searched, search
  time and total time (`crates/core/main.rs:435-495`;
  `crates/core/flags/hiargs.rs:1426-1436`).
- **RG-16.0.0-OUT-031.** Timing strings and durations are measured values and
  MUST be parsed as numbers rather than compared byte-for-byte in generic
  conformance tests. Counts and byte counts are deterministic only once input,
  traversal set, modes and search bounds are fixed.

### 6.3 Colour, buffering and hyperlinks

- **RG-16.0.0-OUT-032.** `--color` accepts `never`, `auto`, `always` and `ansi`.
  `auto` is default and requires a TTY. Missing `TERM`, `TERM=dumb`, or any
  `NO_COLOR` value additionally suppress automatic colour. `always` overrides
  redirection; `ansi` additionally forces ANSI on Windows
  (`crates/core/flags/defs.rs:697-768`).
- **RG-16.0.0-OUT-033.** `--json` suppresses automatic colour. `--vimgrep` does
  not: it follows the conditions of OUT-032, as normal output does.
  `--color=always` controls hyperlink availability too. To emit hyperlinks
  without visible styles, clear each style with `--colors TYPE:none`.
- **RG-16.0.0-OUT-034.** `--colors` accepts repeated
  `{path|line|column|match|highlight}:{fg|bg|style}:value` and `TYPE:none`.
  Named colours are red, blue, green, cyan, magenta, yellow, white and black.
  Values `0..255` or `0x00..0xff` select 256 colours; three comma-separated
  components select RGB. Styles are nobold/bold, nointense/intense,
  nounderline/underline and noitalic/italic. Later specifications merge over
  earlier ones (`crates/printer/src/color.rs:96-125,210-225`).
- **RG-16.0.0-OUT-035.** Defaults on Unix are magenta path, green line, red and
  bold match; Windows path is cyan. Default column/highlight styling is empty
  (`crates/printer/src/color.rs:1-20`). Consumers MUST configure styles rather
  than hard-code an ANSI byte snapshot of another platform.
- **RG-16.0.0-OUT-036.** `-p` means `--color=always --heading --line-number`.
  It does not imply paging and does not disable vimgrep's higher-priority
  field rules (`crates/core/flags/defs.rs:6006-6031`).
- **RG-16.0.0-OUT-037.** `--hyperlink-format` defaults to `none` (also empty),
  enabling opt-in OSC-8 output only when paths and colour escapes are active.
  `{path}` is mandatory in a custom format, absolute, slash-rooted and
  percent-encoded. `{line}` is 1 when line numbers are hidden. `{column}`
  requires `{line}`. It is the number that `--column` prints for the same
  record (OUT-004, OUT-029), also when no column field is shown. It is 1 on
  a record without a column. It is also 1 on every record when the match colour
  is empty and none of `--column`, `-o`, `-r`, `--stats` and `--vimgrep` is given
  (`crates/printer/src/standard.rs:587-603`). `{host}`, `{wslprefix}` are optional
  (`crates/core/flags/defs.rs:3009-3150`;
  `crates/printer/src/hyperlink/mod.rs:480-615`).
- **RG-16.0.0-OUT-038.** Aliases are `cursor`, `default`, `file`, `grep+`,
  `kitty`, `macvim`, `none`, `textmate`, `vscode`, `vscode-insiders`, `vscodium`
  and `zed`. Exact expansion strings are in
  `crates/printer/src/hyperlink/aliases.rs:6-70`; `default` is platform-aware.
  WSL prefix is `wsl$/$WSL_DISTRO_NAME` only on Unix with valid UTF-8.
- **RG-16.0.0-OUT-039.** Buffer auto mode uses line buffering on a TTY and
  block buffering otherwise. `--line-buffered` and `--block-buffered` override
  each other. Their `--no-` forms restore the automatic mode, not the other
  mode (`crates/core/flags/hiargs.rs:848-866`;
  `crates/core/flags/defs.rs:524-553,3846-3879`).
- **RG-16.0.0-OUT-040.** In parallel mode a whole file's output is buffered
  before emission to prevent tearing. File order is therefore nondeterministic
  unless sorted, but individual file output stays contiguous. This is both a
  memory caveat and an ordering observation
  (`crates/core/main.rs:164-239`; `crates/core/flags/doc/template.rg.1:397-416`).

## 7. JSON Lines contract

- **RG-16.0.0-JSON-001.** `--json` MUST emit one compact JSON object per line,
  not a surrounding JSON array, with `type` and `data` top-level keys.
  `--no-json` restores standard output only if JSON currently owns search mode.
  Stats are unconditional. Source authority: `crates/printer/src/jsont.rs:11-46`.
- **RG-16.0.0-JSON-002.** Only searched inputs yielding output get `begin` and
  `end`, because `always_begin_end(false)` is selected. A simplified successful
  sequence is `begin`, zero or more `match`/`context`, `end`, and one final
  `summary`. A match-containing file has at least one match
  (`crates/core/flags/hiargs.rs:613-623`; probe P39).
- **RG-16.0.0-JSON-003.** `begin.data` contains only `path`. `end.data`
  contains `path`, `binary_offset` (nullable) and `stats`
  (`crates/printer/src/jsont.rs:48-84`).
- **RG-16.0.0-JSON-004.** `match` and `context` data contain `path`, `lines`,
  null-or-integer `line_number`, zero-based integer `absolute_offset`, and
  `submatches`. Each submatch has data key `match`, relative byte `start` and
  `end` within lines, and `replacement` when replacement was configured
  (`crates/printer/src/jsont.rs:86-159`).
- **RG-16.0.0-JSON-005.** Every data-bearing string is
  `{ "text": JSON_STRING }` if valid UTF-8, otherwise
  `{ "bytes": STANDARD_BASE64 }`. On Unix path bytes are preserved through
  base64; non-Unix path conversion is lossy. The implemented base64 alphabet
  and padding are RFC 4648 standard (`crates/printer/src/jsont.rs:161-273`;
  probe P40).
- **RG-16.0.0-JSON-006.** Multiline match `lines` may span records and contain
  line terminators. There may be multiple match messages for one input span
  with adjacent submatches; absolute offsets and line numbers apply to the
  message's full span (`tests/json.rs:155-352`).
- **RG-16.0.0-JSON-007.** Per-file and summary `stats` have `elapsed`,
  `searches`, `searches_with_match`, `bytes_searched`, `bytes_printed`,
  `matched_lines`, `matches`. A duration adds `secs`, `nanos`, `human`.
  Summary has aggregate `stats` and `elapsed_total`
  (`crates/printer/src/stats.rs:12-20,150-171`;
  `crates/core/main.rs:453-472`).
- **RG-16.0.0-JSON-008.** The source tests use `deny_unknown_fields` for this
  release (`tests/json.rs:9-145`), but upstream option help says stats may
  expand. Conformance consumers for this exact release may require the listed
  keys, while forward-compatible consumers SHOULD use a versioning policy
  rather than assume this specification describes later versions.
- **RG-16.0.0-JSON-009.** Colour, heading, line presentation, only-matching,
  max columns, vimgrep and similar standard-output controls MUST NOT alter JSON
  structure. Paths occur in JSON records according to the sink regardless of
  typical single-file display suppression. `--replace` is the documented
  exception described in RG-16.0.0-OUT-029.
- **RG-16.0.0-JSON-010.** Search mode selection, not the prose JSON
  documentation alone, determines output-mode conflicts. This installed
  release returns count output for `--json -c` and a path list for
  `--json --files`, with status 0. It does NOT enforce the error claimed by
  `crates/core/flags/defs.rs:3795-3799`; see RG-16.0.0-LIM-004.
- **RG-16.0.0-JSON-011.** Binary suppression MUST NOT be encoded as a normal
  plain-text `match` of the binary bytes. `end.binary_offset` reports the
  observed offset when set (`crates/printer/src/json.rs:820-870`).
- **RG-16.0.0-JSON-012.** JSON conformance tests MUST parse and type-check each
  object, validate base64 and offsets, and treat durations as measurements.
  They MUST NOT compare whole files with timing strings.

## 8. Sorting, parallel execution and determinism

- **RG-16.0.0-SORT-001.** No sort is the default. Parallel traversal does not
  guarantee stable file order; within a line, standard and JSON submatches are
  in match-search order. For cross-file reproducibility a caller MUST select an
  explicit sort or an equivalent controlled traversal (`FAQ.md:154-171`).
- **RG-16.0.0-SORT-002.** `--sort` and `--sortr` accept `none`, `path`,
  `modified`, `accessed` and `created`. `none` removes sorting. Explicit last
  sort wins. Deprecated `--sort-files` means ascending path;
  `--no-sort-files` clears any current sort (`crates/core/flags/defs.rs:6584-6843`).
- **RG-16.0.0-SORT-003.** Any non-`none` sort forces one thread. Ascending path
  sorts directory entries by filename during traversal, then recursively
  visits them. `a/b` can precede `a+`; it is not a global byte-sort of all
  completed path strings (`crates/core/flags/hiargs.rs:772-837,929-938`).
- **RG-16.0.0-SORT-004.** Descending path collects all haystacks then applies
  reverse path comparison. Timestamp sorts attach modified, accessed or
  created times and place metadata failures last when ascending and first when
  descending. Equal elements have no additional documented tie key
  (`crates/core/flags/hiargs.rs:791-836`).
- **RG-16.0.0-SORT-005.** Before searching, unsupported timestamp capability is
  checked via metadata on the current executable and produces an error. A later
  file-specific metadata failure yields `None` for sorting, not a second
  search error (`crates/core/flags/lowargs.rs:715-771`).
- **RG-16.0.0-SORT-006.** `-j NUM` requests an approximate worker count; zero
  selects heuristics. `RIPGREP_THREADS` is consulted only when no explicit `-j`
  was supplied, including configuration arguments. Invalid values fail before
  searching; zero means unset (`crates/core/flags/hiargs.rs:1366-1384`;
  probe P38).
- **RG-16.0.0-SORT-007.** With no sort, explicit threads or environment, the
  measured heuristic is `min(available_parallelism, 12)`. A single explicitly
  non-directory input is also forced to one worker. The heuristic is observed
  implementation policy, not a requirement to use a particular number of CPUs
  (`crates/core/flags/hiargs.rs:172-191,1366-1369`).
- **RG-16.0.0-SORT-008.** `-j1` does not itself guarantee ascending lexical
  file output; it only removes parallel scheduling variance. Directory and root
  order still govern results. Tests needing exact lexicographic transcripts
  MUST use `--sort=path` or compare an explicitly sorted model.

## 9. Configuration, environment and shell interactions

- **RG-16.0.0-ENV-001.** No configuration file is discovered from fixed default
  locations. A config is read iff nonempty `RIPGREP_CONFIG_PATH` exists and
  CLI-only `--no-config` did not appear in the initial parse
  (`crates/core/flags/config.rs:15-53`; `crates/core/flags/parse.rs:64-112`).
- **RG-16.0.0-ENV-002.** Each trimmed nonempty line is exactly one argument;
  lines whose first trimmed byte is `#` are comments. There is no quoting or
  escaping, inline comment rule, or `--flag value` splitting. Use
  `--flag=value` or two lines (`GUIDE.md:542-626`;
  `crates/core/flags/config.rs:84-108`).
- **RG-16.0.0-ENV-003.** Config arguments MUST be prepended to CLI arguments
  and parsed from fresh defaults. Explicit arguments therefore override scalar
  settings. List-valued arguments are accumulated from both sources.
- **RG-16.0.0-ENV-004.** Config-file read errors are printed but ignored, and
  parsing continues with CLI arguments. They do not use the fatal parse-return
  path. On Unix non-UTF-8 lines are OS strings; unsupported conversion errors
  on Windows are reported per line (`crates/core/flags/config.rs:32-53,84-108,
  136-175`).
- **RG-16.0.0-ENV-005.** Contrary to
  `crates/core/flags/doc/template.rg.1:276-279`, the actual prepending permits
  a config `-e` to supply the entire search pattern. Probe P29 ran bare `rg`
  successfully with such a config. This release specification follows source
  and execution, not that sentence.
- **RG-16.0.0-ENV-006.** `RIPGREP_THREADS` follows RG-16.0.0-SORT-006.
  `NO_COLOR`, `TERM` and `WSL_DISTRO_NAME` have their output roles. `PATH`
  controls direct helper resolution. `HOME`, `XDG_CONFIG_HOME`,
  `GIT_CONFIG_GLOBAL` and `GIT_CONFIG_SYSTEM` affect ignores.
- **RG-16.0.0-ENV-007.** If OS current-directory discovery fails, a nonempty
  `PWD` is accepted as fallback without revalidation. Otherwise startup errors
  with "failed to get current working directory" and suggests a deleted CWD
  (`crates/core/flags/hiargs.rs:1470-1490`).
- **RG-16.0.0-ENV-008.** `--generate` emits stock completion scripts for the
  five supported shells and a roff manual. Generated scripts may inspect the
  same environment for completion, notably fish config parsing
  (`crates/core/flags/complete/prelude.fish:1-35`; `FAQ.md:92-151`).
- **RG-16.0.0-ENV-009.** Shells may rewrite slash-prefixed arguments on
  Windows and expand replacement `$name` references in double quotes. These
  are external effects. Use documented shell quoting and `--path-separator`
  where appropriate (`FAQ.md:363-380,783-885`;
  `crates/core/flags/defs.rs:6386-6390`).
- **RG-16.0.0-ENV-010.** Calling by absolute executable path bypasses an `rg`
  alias; `--no-config` does not bypass aliases. Conformance harnesses SHOULD
  invoke an absolute binary and controlled environment rather than a user's
  interactive shell initialisation.

## 10. Diagnostics, termination and I/O errors

- **RG-16.0.0-DIAG-001.** Fatal initialisation errors MUST go to stderr prefixed
  `rg: ` and exit 2. Ordinary result stdout and diagnostics are separate byte
  streams (`crates/core/main.rs:43-65`;
  `crates/core/messages.rs:34-74`).
- **RG-16.0.0-DIAG-002.** Per-file traversal, open, read, helper and write
  errors are generally nonfatal: continue other inputs, remember an error and
  ultimately exit 2 unless quiet found a relevant match
  (`crates/core/main.rs:107-154,164-240`).
- **RG-16.0.0-DIAG-003.** Ordinary exit statuses are 0 match/no error, 1 no
  match/no error and 2 any error. In quiet mode a relevant match yields 0 even
  if another input errored. For `--files-without-match`, "relevant match" means
  a file with no pattern match (`crates/core/main.rs:85-100`;
  `tests/regression.rs:1571-1603`).
- **RG-16.0.0-DIAG-004.** Special list/generate/help modes use 0 on successful
  output, empty type listing gives 1, and unavailable PCRE2 version gives 1.
  These are distinct from an ordinary no-pattern-match exit.
- **RG-16.0.0-DIAG-005.** `--no-messages` suppresses open/read and similar
  ordinary errors but MUST NOT erase the remembered error status. Pattern
  syntax and argument diagnostics remain visible
  (`crates/core/flags/defs.rs:5103-5127`; probes P32-P33).
- **RG-16.0.0-DIAG-006.** `--messages` re-enables ordinary messages.
  `--no-ignore-messages` suppresses only ignore parsing messages;
  `--ignore-messages` re-enables them when general messages are also enabled.
- **RG-16.0.0-DIAG-007.** If an inferred working-directory search yields no
  files, emit "No files were searched" with a debug suggestion and set error
  status. An explicit path yielding no files does not trigger this heuristic
  (`crates/core/main.rs:147-149,231-233,419-433`).
- **RG-16.0.0-DIAG-008.** `--debug` selects debug logging and `--trace` selects
  trace logging, with trace implying debug detail. No-config/deprecated flag
  negations apply only as explicitly catalogued; there are no `--no-debug` or
  `--no-trace` names (`crates/core/flags/parse.rs:115-128`).
- **RG-16.0.0-DIAG-009.** Log lines are `LEVEL|target|file:line: message` when
  file/line metadata exist, or the reduced available form, written to stderr.
  Content includes implementation paths and is diagnostic, not a stable data
  protocol (`crates/core/logger.rs:30-71`).
- **RG-16.0.0-DIAG-010.** A broken stdout or stderr pipe never gives the
  generic error 2 and prints no message. The status is 0 in the listing modes,
  and when the output fails only at the last flush. When the write fails while
  ripgrep prints the matches of a file, that match is not counted, so a search
  of one large file into a closed pipe exits 1. Another stdout write failure
  gives a message and 2 when it happens while matches are printed. At the last
  flush it is not reported and the status stays 0, so status 0 does not prove
  that all output was written. This differs from conventional signal-caused status
  (`crates/core/main.rs:43-64`; `crates/core/messages.rs:47-70`).
- **RG-16.0.0-DIAG-011.** Stats write errors are intentionally ignored by the
  core after the main result. Paths sent to a terminal have control bytes
  sanitised within the limits of RG-16.0.0-OUT-024
  (`crates/core/main.rs:435-495`).
- **RG-16.0.0-DIAG-012.** Binary suppression messages go to the selected
  result stream, not the general error channel: `WARNING: stopped searching
  binary file after match (found "\0" byte around offset N)` and
  `binary file matches (found "\0" byte around offset N)` have exact
  context-dependent forms (`crates/printer/src/standard.rs:1397-1426`).
- **RG-16.0.0-DIAG-013.** Signal termination, operating-system resource
  exhaustion and allocator aborts are outside ordinary exit-code promises.
  Tests MUST spawn and await real processes and inspect their actual OS
  outcome rather than equate such failures to status 2.
- **RG-16.0.0-DIAG-014.** There is no machine-stability guarantee for every
  English error string, debug suggestion or operating-system error suffix.
  Conformance tests MUST distinguish documented fixed notices from
  platform-generated suffixes.
- **RG-16.0.0-DIAG-015.** Quiet does not suppress stderr diagnostics. The
  reference `-q` search with a missing and a matching file printed the missing
  file error and exited 0 (probe P34).

## 11. Limits, open questions, known defects and contradictions

- **RG-16.0.0-LIM-001.** Memory-map use MAY abort the process when a mapped
  file is concurrently truncated. `--no-mmap` avoids that path. Automatic mmap
  is tried when at most ten paths all name files; transformed and stream inputs
  use reads instead (`crates/core/flags/doc/template.rg.1:397-416`;
  `crates/core/flags/hiargs.rs:239-266`).
- **RG-16.0.0-LIM-002.** Default compiled-regex and DFA cache limits are
  100 MiB and 1000 MiB respectively, with nest limit 250. One-pass DFA is
  10 MiB, full DFA limit 1 MiB and state limit 1000
  (`crates/regex/src/config.rs:45-68,241-255`). The flags use binary K/M/G
  multipliers. These are implementation constants for this release, not
  portable memory-usage promises.
- **RG-16.0.0-LIM-003.** Memory can scale with a single line, full multiline
  input, number of workers, each worker's complete file output, vimgrep output,
  PCRE2 needs and captured child stderr. The release does not impose a general
  memory bound (`crates/core/flags/doc/template.rg.1:403-416`).
- **RG-16.0.0-LIM-004.** `defs.rs:3795-3799` says JSON conflicts with other
  output modes are errors, but source mode precedence and probes show
  `--json -c` produces a count and `--json --files` produces a file list.
  Implement the actual precedence in RG-16.0.0-CLI-008 and
  RG-16.0.0-JSON-010, not the inconsistent sentence.
- **RG-16.0.0-LIM-005.** Quiet help says no stdout, but stats are printed.
  Config manual text says the CLI must supply a pattern, but config-only `-e`
  succeeds. Stats help says `-l` and `--files-without-match` disable stats,
  but they print aggregate stats. The help of `-o` promises non-empty matches,
  but without `-U` empty ones are printed. The help of `--ignore-file-case-insensitive`
  does not exclude files named with `--ignore-file`, but their patterns stay
  case-sensitive. The probes resolved these contradictions in
  favour of code; they are documentation defects in this tag, not unspecified
  user behaviour.
- **RG-16.0.0-LIM-006.** mmap changes NUL detection: it inspects an initial few
  KiB plus matched lines, whereas non-mmap checks searched bytes. A file's
  binary classification can therefore vary. `--no-mmap` is the documented way
  to obtain the read-path behaviour, not a universal perfect classifier
  (`GUIDE.md:768-781`).
- **RG-16.0.0-LIM-007.** `crates/core/flags/doc/template.rg.1:256-257` says
  `-uuu` searches the exact content of `grep -r`, but symlinks and raw binary
  output still differ. Treat that statement as guidance, not a precise
  equivalence specification; the option's detailed help governs.
- **RG-16.0.0-LIM-008.** Files tracked by Git are not exempt from gitignore;
  ripgrep does not ask the index. Global config extraction is a regex-based
  approximation. A compatible high-fidelity implementation should use fixture
  tests against the cited ignore engine rather than claim full Git parity
  (`crates/core/flags/doc/template.rg.1:182-187`;
  `crates/ignore/src/gitignore.rs:718-743`).
- **RG-16.0.0-LIM-009.** Cross-platform behaviour not exercised here includes
  Windows path wide-character semantics, creation-time availability, Windows
  colour API selection, filesystem identity and WSL hyperlinks. These require
  separate tests on those targets. The execution evidence does not certify
  them.
- **RG-16.0.0-LIM-010.** Timing and throughput measurements elsewhere in
  `GUIDE.md` and `FAQ.md` are historical examples. They MUST NOT become
  performance acceptance thresholds. PCRE2 backtracking also has no
  default-engine linear-time guarantee.

## 12. Internal implementation observations (non-normative)

- **RG-16.0.0-OBS-001.** Rust matcher construction combines regexes as
  non-capturing alternatives after wrapper-level settings, and performs
  separate literal optimisation. A reimplementation may use a different valid
  architecture (`crates/regex/src/config.rs:164-228`).
- **RG-16.0.0-OBS-002.** Non-multiline PCRE2 searches line by line because the
  default engine's syntactic terminator-stripping facilities are unavailable.
  This explains documented performance, not extra match results
  (`FAQ.md:485-537`).
- **RG-16.0.0-OBS-003.** Full multiline data must be contiguous in memory in
  a block search (RG-16.0.0-RE-019). Every other `-U` search can use a faster
  default-engine path. Whole-input reading before stdin matching may be
  observable in memory and latency (`crates/core/flags/defs.rs:4532-4545`).
- **RG-16.0.0-OBS-004.** Default line rolling buffer capacity is 64 KiB, but it
  is not a maximum line size (`crates/searcher/src/line_buffer.rs:1-20`).
- **RG-16.0.0-OBS-005.** Parallel search uses recursive traversal as its work
  source, a printer buffer per worker and one final aggregate stats object
  (`crates/core/main.rs:157-240`). Only resulting atomic-file grouping is
  user-visible; scheduling is not a conformance criterion.
- **RG-16.0.0-OBS-006.** Stats text starts with a blank line. Its field order is
  explicitly shown in `print_stats` and can be hardened for this release, but
  timing values differ every run (`crates/core/main.rs:473-495`).
- **RG-16.0.0-OBS-007.** A single discovered non-file produces debug text
  rather than a normal error. Loop errors and broken links under `-L` can
  affect status. Use `--debug` to explain filters in a failing real fixture.
- **RG-16.0.0-OBS-008.** The printed default hostname and hyperlink setup can
  be seen with `--debug`. Hyperlink aliasing and hostname APIs are supporting
  implementation details; visible OSC-8 bytes are the relevant contract.

## 13. Real probe evidence

### 13.1 Method

- **RG-16.0.0-VAL-001.** Probes used the installed absolute binary above and a
  temporary real directory containing ordinary files, CRLF records, invalid
  UTF-8, NUL, gzip content, a symlink and local ignore files. No mock or shim
  substituted for rg. All outputs below were captured from subprocesses.
- **RG-16.0.0-VAL-002.** Probe CWD was the fixture repository. Unless stated,
  stdin was `/dev/null`, `GIT_CONFIG_GLOBAL` pointed at the fixture global
  config, and config/thread/colour environment variables were unset. Commands
  show `rg` for `/opt/homebrew/bin/rg`. `bytes repr` preserves CR/LF/NUL.
- **RG-16.0.0-VAL-003.** The fixture `plain.txt` contained exactly
  `needle\nnone\nneedle needle\n`. `sample.txt` contained
  `alpha\nbeta beta\nALPHA\n(-2)\nlast\n`. `multi.txt` was
  `one\r\ntwo\r\nthree\r\n`. These fixtures determine expected counts and
  offsets without relying on upstream golden files.

Selected exact probes and results:

| ID | Command | Status; stdout; stderr |
|---|---|---|
| P01 | `rg --files --sort=path` | 0; omitted `gitignored.txt`, `local.txt`, `global.txt`, `.hidden.txt`, `rgignored.txt`; retained `restored.txt`; empty |
| P02 | `rg -uuu --files --sort=path` | 0; additionally listed `.git/info/exclude`, all dotfiles and all ignored text files, but not the symlink; empty |
| P03 | `rg --no-ignore-global --files --sort=path` | 0; restored `global.txt`, still excluded `local.txt`; empty |
| P04 | `rg --files --sort=path --hidden -g '*.txt' -g '!sample.txt'` | 0; included `.hidden.txt` and ignored `*.txt`, excluded `sample.txt` and non-txt files; empty |
| P05 | `rg needle gitignored.txt` | 0; `needle in gitignored\n`; empty |
| P06 | `rg --sort=path -c needle plain.txt sample.txt` | 0; `plain.txt:2\n`; empty |
| P07 | `rg --sort=path --include-zero -c needle plain.txt sample.txt` | 0; `plain.txt:2\nsample.txt:0\n`; empty |
| P08 | `rg --vimgrep needle plain.txt` | 0; `plain.txt:1:1:needle\nplain.txt:3:1:needle needle\nplain.txt:3:8:needle needle\n`; empty |
| P09 | `rg -e '(a)(lpha)' -r '${2}-${1}-$$' sample.txt` | 0; `lpha-a-$\n`; empty |
| P10 | `rg -w -e -2 sample.txt` | 0; `(-2)\n`; empty |
| P11 | `rg '\n' sample.txt` | 2; empty; `rg: the literal "\n" is not allowed in a regex` plus multiline suggestion |
| P12 | `rg -P '(?<=needle) needle' plain.txt` | 0; `needle needle\n`; empty |
| P13 | `rg 'two$' multi.txt` | 1; empty; empty |
| P14 | `rg --crlf 'two$' multi.txt` | 0; `two\r\n`; empty |
| P15 | `rg -j1 -U 'one\r\ntwo' multi.txt` | 0; `one\r\ntwo\r\n`; empty |
| P16 | `rg -j1 -U 'one.*three' multi.txt` | 1; empty; empty |
| P17 | `rg -j1 -U --multiline-dotall 'one.*three' multi.txt` | 0; all three CRLF lines; empty |
| P18 | `rg -M4 needle plain.txt` | 0; two `[Omitted long matching line]\n`; empty |
| P19 | `rg -M4 --max-columns-preview needle plain.txt` | 0; two `need [... omitted end of long line]\n`; empty |
| P20 | `rg --stop-on-nonmatch needle plain.txt` | 0; `needle\n`; empty |
| P21 | `rg -f /dev/null plain.txt` | 1; empty; empty |
| P22 | `rg -v -f /dev/null plain.txt` | 0; all three plain lines; empty |
| P23 | `printf-like stdin 'alpha\nbeta\n' \| rg alpha` | 0; `alpha\n`; empty |
| P24 | `rg alpha` with `/dev/null` stdin | 0; `sample.txt:alpha\npatterns.txt:alpha\nconfig.args:--regexp=alpha\n`; empty |
| P25 | `rg --files --max-depth=0 .` | 1; empty; empty |
| P26/P27 | `rg -uuu [-L] --files --sort=path` | 0; `link.txt` appeared only with `-L`; empty |
| P28 | `rg -z needle compressed-alone` | 0; `needle compressed\n`; empty |
| P29 | `rg` with config `--regexp=alpha` and `--max-columns=4` | 0; omitted-long-line notice for each of three files; empty |
| P30 | same config, `rg -M0` | 0; full alpha lines from those three files; empty |
| P31 | same config, `rg --no-config alpha` | 0; same three full alpha lines; empty |
| P32 | `rg needle missing.txt` | 2; empty; missing-file OS error |
| P33 | `rg --no-messages needle missing.txt` | 2; empty; empty |
| P34 | `rg -q needle missing.txt plain.txt` | 0; empty; missing-file error remains on stderr |
| P35 | `rg -m0 alpha sample.txt` | 1; empty; empty |
| P36 | `rg -l0 needle plain.txt` | 0; bytes `plain.txt\x00`; empty |
| P37 | stdin `aaa\x00needle\x00`, `rg --null-data needle -` | 0; bytes `needle\x00`; empty |
| P38 | `RIPGREP_THREADS=invalid rg alpha sample.txt` | 2; empty; `invalid RIPGREP_THREADS value` |
| P40 | `rg -j1 --json -a needle invalid.bin` | 0; match lines `{bytes:"bmVlZGxl/wo="}` decoding `needle\xff\n`; empty |
| P41 | `rg --no-config needle binary.dat` | 0; `binary file matches (found "\0" byte around offset 13)\n`; empty |

- **RG-16.0.0-VAL-004.** P39 ran `rg -j1 --json needle plain.txt`. It exited 0,
  produced message types `begin,match,match,end,summary`, and empty stderr.
  First match had path `plain.txt`, lines `needle\n`, line 1, absolute offset 0
  and submatch `[0,6)`. Second had lines `needle needle\n`, line 3, offset 12
  and submatches `[0,6)` and `[7,13)`.
- **RG-16.0.0-VAL-005.** `rg --json -c needle plain.txt` returned `2\n` with
  status 0. `rg --json --files plain.txt` returned `plain.txt\n` with status 0.
  These actual results support RG-16.0.0-LIM-004.
- **RG-16.0.0-VAL-006.** `rg -q --stats needle plain.txt` returned stats with
  3 matches, 2 matched lines, 1 file with matches, 1 file searched, 0 bytes
  printed and 26 bytes searched. Durations are deliberately not treated as
  constants. Against the retained source's `Cargo.toml`,
  `rg --stats -l ripgrep /tmp/ripgrep-16.0.0/Cargo.toml` printed its path then
  stats with 14 matches and 14 matched lines. Replacing `-l ripgrep` with
  `--files-without-match not-a-present-pattern` printed its path then all-zero
  match stats except one file searched and 3205 bytes searched. These verify
  quiet/statistics and path-list/statistics behaviour.
- **RG-16.0.0-VAL-007.** `rg --in=paths.txt --sort=path alpha` read CRLF paths
  and returned `sample.txt:alpha\n`. Adding positional `sample.txt` searched
  it again and produced the same result a second time, demonstrating ordered
  source splicing and lack of implied de-duplication.
- **RG-16.0.0-VAL-008.** Additional real probes confirmed that
  `--max-filesize=0`, `-T txt` and `-g '!plain.txt'` do not suppress an
  explicitly named `plain.txt`; all returned both matching lines and status 0.
  No source checkout or target repository file other than this specification
  was used as a writable probe fixture. Scratch state was isolated and removed
  after validation. The source checkout remains.

## 14. Built-in file-type snapshot

The complete 231-entry mapping is data in
`crates/ignore/src/default_types.rs:1-393`, rather than derived or illustrative
examples. A release-conformance fixture can reproduce it with
`rg --type-list > effective-types.txt`, compare it line-for-line with the
expected generated mapping, and check that the output has 231 LF-terminated
entries. Its SHA-256 is
`3572841b91c4ae3e95f35a4673952f4bb6b897c02e66eeb3796cc0cdb00e1602`,
measured with `rg --type-list | shasum -a 256`. The exact bytes including the
final LF participate in this hash. Any mismatch requires inspection of custom
`--type-add` or `--type-clear` arguments before attributing it to defaults.

## 15. Complete option catalogue

Notation: `switch` takes no value. `VALUE` is exact source metavariable.
`neg:` lists the negated spelling. `alias:` lists additional accepted long
names. A dash means none. Effects are abbreviated here and completed by the
referenced behavioural sections. The catalogue has 108 logical options; this
includes 108 requirements `OPT-001` through `OPT-108`.

| Requirement | Accepted spelling and input | Default and principal effect | Source |
|---|---|---|---|
| RG-16.0.0-OPT-001 | `-A NUM`, `--after-context=NUM` | 0; after-context lines | `defs.rs:162-346` |
| RG-16.0.0-OPT-002 | `--auto-hybrid-regex`; neg:`--no-auto-hybrid-regex` | off; deprecated engine auto | `defs.rs:248-346` |
| RG-16.0.0-OPT-003 | `-B NUM`, `--before-context=NUM` | 0; before-context lines | `defs.rs:347-432` |
| RG-16.0.0-OPT-004 | `--binary`; neg:`--no-binary` | auto; search binary with suppression | `defs.rs:433-523` |
| RG-16.0.0-OPT-005 | `--block-buffered`; neg:`--no-block-buffered` | auto by TTY; force block | `defs.rs:524-583` |
| RG-16.0.0-OPT-006 | `-b`, `--byte-offset`; neg:`--no-byte-offset` | off; zero-based byte offset | `defs.rs:584-643` |
| RG-16.0.0-OPT-007 | `-s`, `--case-sensitive` | default; case sensitive | `defs.rs:644-696` |
| RG-16.0.0-OPT-008 | `--color=WHEN`: never/auto/always/ansi | auto; colour/hyperlink availability | `defs.rs:697-819` |
| RG-16.0.0-OPT-009 | `--colors=COLOR_SPEC` | platform defaults; repeat/merge styles | `defs.rs:820-950` |
| RG-16.0.0-OPT-010 | `--column`; neg:`--no-column` | vimgrep implies; byte column | `defs.rs:951-1003` |
| RG-16.0.0-OPT-011 | `-C NUM`, `--context=NUM` | 0; both contexts | `defs.rs:1004-1143` |
| RG-16.0.0-OPT-012 | `--context-separator=SEPARATOR`; neg:`--no-context-separator` | `--`; chunk separator | `defs.rs:1144-1252` |
| RG-16.0.0-OPT-013 | `-c`, `--count` | off; count selected lines | `defs.rs:1253-1327` |
| RG-16.0.0-OPT-014 | `--count-matches` | off; count individual matches | `defs.rs:1328-1387` |
| RG-16.0.0-OPT-015 | `--crlf`; neg:`--no-crlf` | off; CRLF terminator | `defs.rs:1388-1461` |
| RG-16.0.0-OPT-016 | `--debug` | warn logging; debug stderr | `defs.rs:1462-1511` |
| RG-16.0.0-OPT-017 | `--dfa-size-limit=NUM+SUFFIX?` | engine default; lazy DFA bytes | `defs.rs:1512-1587` |
| RG-16.0.0-OPT-018 | `-E`, `--encoding=ENCODING`; neg:`--no-encoding` | auto; auto/none/label | `defs.rs:1588-1696` |
| RG-16.0.0-OPT-019 | `--engine=ENGINE`: default/pcre2/auto | default; choose matcher | `defs.rs:1697-1788` |
| RG-16.0.0-OPT-020 | `--field-context-separator=SEPARATOR` | `-`; context field separator | `defs.rs:1789-1896` |
| RG-16.0.0-OPT-021 | `--field-match-separator=SEPARATOR` | `:`; match field separator | `defs.rs:1897-1992` |
| RG-16.0.0-OPT-022 | `-f PATTERNFILE`, `--file=PATTERNFILE` | none; read pattern lines | `defs.rs:1993-2136` |
| RG-16.0.0-OPT-023 | `--files` | off; list searched paths | `defs.rs:2137-2179` |
| RG-16.0.0-OPT-024 | `-l`, `--files-with-matches` | off; paths with matches | `defs.rs:2180-2235` |
| RG-16.0.0-OPT-025 | `--files-without-match` | off; paths without matches | `defs.rs:2236-2290` |
| RG-16.0.0-OPT-026 | `-F`, `--fixed-strings`; neg:`--no-fixed-strings` | off; literal patterns | `defs.rs:2291-2346` |
| RG-16.0.0-OPT-027 | `-L`, `--follow`; neg:`--no-follow` | off; follow symlinks | `defs.rs:2347-2404` |
| RG-16.0.0-OPT-028 | `--generate=KIND` | none; man/five shell completions | `defs.rs:2405-2517` |
| RG-16.0.0-OPT-029 | `-g GLOB`, `--glob=GLOB` | none; ordered include/exclude | `defs.rs:2518-2613` |
| RG-16.0.0-OPT-030 | `--glob-case-insensitive`; neg:`--no-glob-case-insensitive` | off; fold command globs | `defs.rs:2614-2670` |
| RG-16.0.0-OPT-031 | `-G GLOB`, `--glob-not=GLOB` | none; exclude glob | `defs.rs:2671-2761` |
| RG-16.0.0-OPT-032 | `--heading`; neg:`--no-heading` | TTY, except vimgrep; grouped paths | `defs.rs:2762-2820` |
| RG-16.0.0-OPT-033 | `-h`, `--help` | no search; short/long help | `defs.rs:2821-2880` |
| RG-16.0.0-OPT-034 | `-.`, `--hidden`; neg:`--no-hidden` | skip hidden; include hidden | `defs.rs:2881-2947` |
| RG-16.0.0-OPT-035 | `--hostname-bin=COMMAND` | platform call; helper hostname | `defs.rs:2948-3008` |
| RG-16.0.0-OPT-036 | `--hyperlink-format=FORMAT` | none; alias/custom OSC-8 | `defs.rs:3009-3201` |
| RG-16.0.0-OPT-037 | `--iglob=GLOB` | none; case-folded include/exclude | `defs.rs:3202-3258` |
| RG-16.0.0-OPT-038 | `-i`, `--ignore-case` | off; case-insensitive | `defs.rs:3259-3319` |
| RG-16.0.0-OPT-039 | `--ignore-file=PATH` | none; additional low-precedence rules | `defs.rs:3320-3382` |
| RG-16.0.0-OPT-040 | `--ignore-file-case-insensitive`; neg:`--no-ignore-file-case-insensitive` | off; fold rules of discovered ignore files | `defs.rs:3383-3440` |
| RG-16.0.0-OPT-041 | `--in=INPUTFILE` | none; line-delimited path source | `defs.rs:3441-3486` |
| RG-16.0.0-OPT-042 | `--in0=INPUTFILE` | none; NUL-delimited path source | `defs.rs:3487-3638` |
| RG-16.0.0-OPT-043 | `--include-zero`; neg:`--no-include-zero` | off; print zero counts | `defs.rs:3639-3686` |
| RG-16.0.0-OPT-044 | `-v`, `--invert-match`; neg:`--no-invert-match` | off; select nonmatches | `defs.rs:3687-3744` |
| RG-16.0.0-OPT-045 | `--json`; neg:`--no-json` | off; JSON Lines plus stats | `defs.rs:3745-3845` |
| RG-16.0.0-OPT-046 | `--line-buffered`; neg:`--no-line-buffered` | auto by TTY; force flush lines | `defs.rs:3846-3909` |
| RG-16.0.0-OPT-047 | `-n`, `--line-number` | contextual default; one-based lines | `defs.rs:3910-3962` |
| RG-16.0.0-OPT-048 | `-N`, `--no-line-number` | contextual default; suppress lines | `defs.rs:3963-4018` |
| RG-16.0.0-OPT-049 | `-x`, `--line-regexp` | off; whole-line matches | `defs.rs:4019-4069` |
| RG-16.0.0-OPT-050 | `--max-bytes=NUM` | unlimited; per-input bytes | `defs.rs:4070-4126` |
| RG-16.0.0-OPT-051 | `-M NUM`, `--max-columns=NUM` | unlimited/zero; presentation cap bytes | `defs.rs:4127-4184` |
| RG-16.0.0-OPT-052 | `--max-columns-preview`; neg:`--no-max-columns-preview` | off; long-line prefix | `defs.rs:4185-4239` |
| RG-16.0.0-OPT-053 | `-m NUM`, `--max-count=NUM` | unlimited; selected-line cap | `defs.rs:4240-4303` |
| RG-16.0.0-OPT-054 | `-d NUM`, `--max-depth=NUM`; alias:`--maxdepth` | unlimited; descent depth | `defs.rs:4304-4371` |
| RG-16.0.0-OPT-055 | `--max-filesize=NUM+SUFFIX?` | unlimited; discovered file cap | `defs.rs:4372-4427` |
| RG-16.0.0-OPT-056 | `--mmap`; neg:`--no-mmap` | auto; try/never memory maps | `defs.rs:4428-4491` |
| RG-16.0.0-OPT-057 | `-U`, `--multiline`; neg:`--no-multiline` | off; cross-line matches | `defs.rs:4492-4579` |
| RG-16.0.0-OPT-058 | `--multiline-dotall`; neg:`--no-multiline-dotall` | off; dot includes terminators with `-U` | `defs.rs:4580-4641` |
| RG-16.0.0-OPT-059 | `--no-config` | off; skip environment config | `defs.rs:4642-4686` |
| RG-16.0.0-OPT-060 | `--no-ignore`; neg:`--ignore` | honour ignores; disable all implicit | `defs.rs:4687-4758` |
| RG-16.0.0-OPT-061 | `--no-ignore-dot`; neg:`--ignore-dot` | honour `.ignore`/`.rgignore` | `defs.rs:4759-4807` |
| RG-16.0.0-OPT-062 | `--no-ignore-exclude`; neg:`--ignore-exclude` | honour local exclude | `defs.rs:4808-4854` |
| RG-16.0.0-OPT-063 | `--no-ignore-files`; neg:`--ignore-files` | honour `--ignore-file` | `defs.rs:4855-4900` |
| RG-16.0.0-OPT-064 | `--no-ignore-global`; neg:`--ignore-global` | honour global ignores | `defs.rs:4901-4948` |
| RG-16.0.0-OPT-065 | `--no-ignore-messages`; neg:`--ignore-messages` | show; control ignore parse messages | `defs.rs:4949-4997` |
| RG-16.0.0-OPT-066 | `--no-ignore-parent`; neg:`--ignore-parent` | honour parent ignores | `defs.rs:4998-5046` |
| RG-16.0.0-OPT-067 | `--no-ignore-vcs`; neg:`--ignore-vcs` | honour VCS ignores | `defs.rs:5047-5102` |
| RG-16.0.0-OPT-068 | `--no-messages`; neg:`--messages` | show; suppress ordinary I/O messages | `defs.rs:5103-5149` |
| RG-16.0.0-OPT-069 | `--no-pcre2-unicode`; neg:`--pcre2-unicode` | Unicode on; deprecated global form | `defs.rs:5150-5197` |
| RG-16.0.0-OPT-070 | `--no-require-git`; neg:`--require-git` | require repo for git rules | `defs.rs:5198-5251` |
| RG-16.0.0-OPT-071 | `--no-unicode`; neg:`--unicode` | Unicode on; byte classes instead | `defs.rs:5252-5330` |
| RG-16.0.0-OPT-072 | `-0`, `--null` | LF path records; NUL path records | `defs.rs:5331-5379` |
| RG-16.0.0-OPT-073 | `--null-data` | off; NUL data records, imply text | `defs.rs:5380-5444` |
| RG-16.0.0-OPT-074 | `--one-file-system`; neg:`--no-one-file-system` | cross filesystems; constrain per root | `defs.rs:5445-5504` |
| RG-16.0.0-OPT-075 | `-o`, `--only-matching` | off; each match; empty matches as in RE-013 | `defs.rs:5505-5551` |
| RG-16.0.0-OPT-076 | `--path-separator=SEPARATOR` | native; exactly one display byte | `defs.rs:5552-5640` |
| RG-16.0.0-OPT-077 | `--passthru`; alias:`--passthrough` | off; all input lines | `defs.rs:5641-5697` |
| RG-16.0.0-OPT-078 | `-P`, `--pcre2`; neg:`--no-pcre2` | default engine; feature-gated PCRE2 | `defs.rs:5698-5776` |
| RG-16.0.0-OPT-079 | `--pcre2-version` | no search; show linked PCRE2 info | `defs.rs:5777-5818` |
| RG-16.0.0-OPT-080 | `--pre=COMMAND`; neg:`--no-pre` | none; direct external transform | `defs.rs:5819-5936` |
| RG-16.0.0-OPT-081 | `--pre-glob=GLOB` | all with pre; restrict transformed paths | `defs.rs:5937-6005` |
| RG-16.0.0-OPT-082 | `-p`, `--pretty` | off; always colour/heading/lines | `defs.rs:6006-6062` |
| RG-16.0.0-OPT-083 | `-q`, `--quiet` | off; existence only, stop early | `defs.rs:6063-6129` |
| RG-16.0.0-OPT-084 | `--regex-size-limit=NUM+SUFFIX?` | engine default; compiled regex bytes | `defs.rs:6130-6209` |
| RG-16.0.0-OPT-085 | `-e PATTERN`, `--regexp=PATTERN` | positional fallback; add pattern | `defs.rs:6210-6338` |
| RG-16.0.0-OPT-086 | `-r REPLACEMENT`, `--replace=REPLACEMENT` | none; output substitution | `defs.rs:6339-6432` |
| RG-16.0.0-OPT-087 | `-z`, `--search-zip`; neg:`--no-search-zip` | off; external decompression | `defs.rs:6433-6511` |
| RG-16.0.0-OPT-088 | `-S`, `--smart-case` | off; conditional case folding | `defs.rs:6512-6583` |
| RG-16.0.0-OPT-089 | `--sort-files`; neg:`--no-sort-files` | no sort; deprecated path sort | `defs.rs:6584-6671` |
| RG-16.0.0-OPT-090 | `--sort=SORTBY` | none; ascending five choices | `defs.rs:6672-6772` |
| RG-16.0.0-OPT-091 | `--sortr=SORTBY` | none; descending five choices | `defs.rs:6773-6886` |
| RG-16.0.0-OPT-092 | `--stats`; neg:`--no-stats` | off except JSON; aggregate stats | `defs.rs:6887-6942` |
| RG-16.0.0-OPT-093 | `--stop-on-nonmatch` | off; stop after matching run | `defs.rs:6943-7001` |
| RG-16.0.0-OPT-094 | `-a`, `--text`; neg:`--no-text` | auto binary; disable binary filtering | `defs.rs:7002-7081` |
| RG-16.0.0-OPT-095 | `-j NUM`, `--threads=NUM` | zero/heuristic; approximate workers | `defs.rs:7082-7146` |
| RG-16.0.0-OPT-096 | `--trace` | warn logging; verbose internal logs | `defs.rs:7147-7191` |
| RG-16.0.0-OPT-097 | `--trim`; neg:`--no-trim` | off; remove initial ASCII whitespace | `defs.rs:7192-7237` |
| RG-16.0.0-OPT-098 | `-t TYPE`, `--type=TYPE` | unrestricted types; select | `defs.rs:7238-7313` |
| RG-16.0.0-OPT-099 | `--type-add=TYPESPEC` | defaults active; add glob/include | `defs.rs:7314-7400` |
| RG-16.0.0-OPT-100 | `--type-clear=TYPE` | defaults active; clear type | `defs.rs:7401-7462` |
| RG-16.0.0-OPT-101 | `-T TYPE`, `--type-not=TYPE` | unrestricted types; exclude | `defs.rs:7463-7542` |
| RG-16.0.0-OPT-102 | `--type-list` | off; show definitions | `defs.rs:7543-7585` |
| RG-16.0.0-OPT-103 | `-u`, `--unrestricted` | zero; 1/2/3 filtering reduction | `defs.rs:7586-7669` |
| RG-16.0.0-OPT-104 | `-V`, `--version` | no search; short/long version | `defs.rs:7670-7725` |
| RG-16.0.0-OPT-105 | `--vimgrep` | off; each match with path/position | `defs.rs:7726-7781` |
| RG-16.0.0-OPT-106 | `-H`, `--with-filename` | multiple-input default; force path | `defs.rs:7782-7833` |
| RG-16.0.0-OPT-107 | `-I`, `--no-filename` | single-input default; suppress path | `defs.rs:7834-7892` |
| RG-16.0.0-OPT-108 | `-w`, `--word-regexp` | off; half-word boundaries | `defs.rs:7893-7947` |

## 16. Conformance and validation programme

- **RG-16.0.0-CON-001.** Build a real fixture matrix rather than mocks. Run
  the implementation as a subprocess, capture stdin/stdout/stderr as bytes,
  compare statuses, and vary environment and terminal attachment explicitly.
- **RG-16.0.0-CON-002.** Include parser cases for attached values, clusters,
  `--`, leading-dash patterns, missing values, invalid UTF-8, repeated options,
  config precedence and all 108 catalogue entries. `--help` should list every
  nonnegative primary option; compare accepted names with `FLAGS` rather than
  rely only on prose.
- **RG-16.0.0-CON-003.** Test positional extraction with zero, one and several
  patterns; duplicate patterns; empty pattern files; implicit/explicit stdin;
  `--in`/`--in0` (terminated, unterminated, empty, invalid and mixed sources);
  and stdin double consumption. Upstream anchors are `tests/input.rs:1-252`.
- **RG-16.0.0-CON-004.** Cross-product matching tests MUST cover default/PCRE2,
  Unicode on/off, fixed/case/boundary/inversion, LF/CRLF/NUL, and multiline on/
  off/dotall. Use valid and invalid UTF-8 and empty matches. Include the
  default-engine prohibited-newline and PCRE2 no-match distinction.
- **RG-16.0.0-CON-005.** Traversal MUST exercise each precedence class, nested
  negations, parent boundaries, no-require-git, case options, hidden
  whitelisting, types and all four `-u` levels. Use real `.git` and
  `.git/info/exclude`; no fake in-process ignorematcher.
- **RG-16.0.0-CON-006.** Test explicit versus discovered symlinks and binary
  files; root file versus root directory; loops, broken links, depth and size
  boundaries; stdout redirection below a root; and missing/unreadable inputs.
  Upstream anchors include `tests/binary.rs:1-468` and
  `tests/regression.rs:1571-1910`.
- **RG-16.0.0-CON-007.** Output tests MUST compare bytes for headings, fields,
  context coalescing/separators, empty separators, only-matching, vimgrep,
  count/count-matches/include-zero, replacement, trim, max-columns variants,
  NUL path/data records and quiet/status. Disable colour unless testing ANSI.
- **RG-16.0.0-CON-008.** JSON tests MUST decode each stream, require exact
  message ordering for deterministic one-file probes, verify base64 and every
  byte offset, and avoid measured timing snapshots. Anchor to
  `tests/json.rs:9-145` and P39/P40.
- **RG-16.0.0-CON-009.** Test sorting repeatedly with a sort selected and with
  default parallel execution. Ascending nested path cases must distinguish
  `a/b` from `a+`; timestamps need controlled real mtimes and a documented tie
  policy. Do not infer default deterministic output from one lucky run.
- **RG-16.0.0-CON-010.** Preprocessor and compression tests MUST execute real
  helpers where available, assert argv/stdin transformation, helper
  non-zero statuses, suffix and magic routes, passthrough and absence fallback.
  Skip unavailable optional system programs explicitly rather than mock them.
- **RG-16.0.0-CON-011.** Config/environment tests MUST isolate values of every
  variable in section 9 and test deleted-CWD/PWD fallback where the platform
  permits. Shell tests should separately identify shell quoting from rg
  parsing failures.
- **RG-16.0.0-CON-012.** Stream error tests should include early-closing
  readers to verify graceful status 0. Ordinary unreadable files should yield
  status 2 with and without message suppression; quiet must be tested with
  both match and error present.
- **RG-16.0.0-CON-013.** Use pinned upstream tests as minimum examples:
  `tests/misc.rs`, `feature.rs`, `multiline.rs`, `max_bytes.rs`, `json.rs`,
  `binary.rs`, `input.rs` and `regression.rs`. Their presence does not remove
  the need for cases called out in this document.
- **RG-16.0.0-CON-014.** For each failure report, record requirement ID, exact
  argv, directory tree bytes, environment, actual/expected stdout/stderr,
  status and source citation. Do not adjust expected output to force green;
  first classify the defect against the source and documented contradictions.
- **RG-16.0.0-CON-015.** Validate the built-in types by comparing effective
  `--type-list` to section 14, then test include/import/clear and positive,
  negative/all selections separately. The listing alone does not test matching.
- **RG-16.0.0-CON-016.** When tolerances are necessary, limit them to timing,
  available hardware, helper availability, OS error wording or explicitly
  terminal/platform-dependent behaviour. Never weaken byte-exact text, count,
  path or JSON assertions instead of locating the cause.

## 17. Requirement-count traceability

The following inventory includes every unique requirement ID used above.
`Catalogue` treats each complete option row as a requirement. `Behaviour` and
`Evidence` are normative or measured statements respectively. The normative
requirements are still scoped to this one release; no section confers an
unwritten stability guarantee.

| Area | ID range | Count | Principal coverage |
|---|---:|---:|---|
| META | RG-16.0.0-META-001..006 | 6 | source identity, scope, evidence |
| CLI | RG-16.0.0-CLI-001..010 | 10 | parser, special modes, precedence |
| INPUT | RG-16.0.0-INPUT-001..015 | 15 | patterns, paths, stdin, path lists |
| RE | RG-16.0.0-RE-001..027 | 27 | grammar, engines, Unicode, records, NUL |
| ENC | RG-16.0.0-ENC-001..005 | 5 | BOM, transcoding, raw bytes |
| TRAV | RG-16.0.0-TRAV-001..010 | 10 | roots, recursion, links, stdout |
| IGN | RG-16.0.0-IGN-001..017 | 17 | hidden, globs, ignore hierarchy |
| TYPE | RG-16.0.0-TYPE-001..007 | 7 | type construction and listing |
| PROC | RG-16.0.0-PROC-001..013 | 13 | preprocess, decompress, hostname security |
| OUT | RG-16.0.0-OUT-001..040 | 40 | fields, summaries, colour, stats, buffering |
| JSON | RG-16.0.0-JSON-001..012 | 12 | JSON Lines schema and encoding |
| SORT | RG-16.0.0-SORT-001..008 | 8 | order, workers, environment |
| ENV | RG-16.0.0-ENV-001..010 | 10 | config, env, shell behaviour |
| DIAG | RG-16.0.0-DIAG-001..015 | 15 | statuses, logging, I/O termination |
| LIM | RG-16.0.0-LIM-001..010 | 10 | limits, defects, uncertainties |
| OBS | RG-16.0.0-OBS-001..008 | 8 | non-normative implementation facts |
| VAL | RG-16.0.0-VAL-001..008 | 8 | real probe methodology and evidence |
| OPT | RG-16.0.0-OPT-001..108 | 108 | complete option inventory |
| CON | RG-16.0.0-CON-001..016 | 16 | validation and traceability programme |
| **Total** | | **345** | |

The catalogue was checked against the 108 `impl Flag` definitions. The
behavioural evidence was additionally cross-referenced to the low/high argument
semantics and real 16.0.0 execution, not solely to generated help prose.
