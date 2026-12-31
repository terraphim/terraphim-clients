# terraphim-grep 3.1.3 current-main supplement: `--rule`

| Item | Value |
|------|-------|
| Base specification | [terraphim-grep 3.1.3](terraphim-grep-3.1.3.md) |
| Version | 3.1.3 (workspace version; unreleased current-main delta) |
| Workspace version | 3.1.3 (unchanged) |
| Current-main source | `a170e08d68e8943deb682c43cfc70a8fd9cfcfc3` |
| Addition | `--rule FILE`, merged after the released 3.1.3 source in change #718 |
| Tracking | terraphim-clients#725 |
| Status | Unreleased current-main delta. The released 3.1.3 binary does not include this interface. |

This is an additive specification. The base document remains canonical for the
released binary and for every behaviour not changed here. The source wins if
there is a disagreement. This supplement is not permission for an older 3.1.3
release to claim `--rule`.

## R1. Scope and non-goals

The supplement defines the `--rule` argument, rule-file format, candidate
selection, Rust and Blood scanning, failure-closed behaviour, allow-list
accounting, output and exit status. It does not define a general rule language,
search query grammar, JSON report, rule discovery, or arbitrary linter backends.

The following identifiers are normative: `GREP-3.1.3-RULE-NNN`.

Source anchors are `crates/terraphim_grep/src/main.rs::run_rule` and
`crates/terraphim_grep/src/rule_check.rs`. Tests are real built-binary tests in
`crates/terraphim_grep/tests/rule_check.rs`; no mocks are used.

## R2. Command line and failure rules

- **GREP-3.1.3-RULE-001** `--rule FILE` MUST select rule-check mode, and MUST
  conflict with `query`, `--folder`, `--role`, `--thesaurus`, `--role-config`,
  `--kg-path`, `--context`, `--max-results`, `--haystack`, `--force-rlm`,
  `--answer`, `--files`, `--search-only`/`--no-rlm`, `--exact` and `--json`.
  It is a CLI option, not a bare `rule` update-style command.
- **GREP-3.1.3-RULE-002** The root MUST default to `.`. A single `--paths`
  root MUST be accepted; more than one root MUST return
  `Error: --rule checks one root; give a single --paths` and exit 2. The root
  MUST be an existing directory.
- **GREP-3.1.3-RULE-003** A build without `code-search` MUST refuse rule mode
  with `Error: --rule needs a build with the code-search feature` and exit 2;
  it MUST NOT report an empty successful check.
- **GREP-3.1.3-RULE-004** A missing or invalid rule file, a `calls` array with
  no entries, an invalid allow-list, a missing root, or an unreadable input MUST
  fail with exit 2, apart from the missing-allow-list exception in RULE-012.
  The program MUST NOT produce a successful report or partial certification.
  Detail text follows the `Error: <context chain>` contract of the base
  specification.

## R3. Rule file

The rule is UTF-8 JSON with `deny_unknown_fields`; name, message, advice,
`calls`, `modules`, `shell_commands`, `blood_names` and `allowlist` are
required. `max_matches` defaults to 1,000,000.

| Field | Type | Meaning |
|---|---|---|
| `name` | string | Identifies the rule in output. |
| `message` | string | Describes the banned construct. |
| `advice` | string | Final failure advice. |
| `calls` | array of strings | Banned call/function names; MUST be nonempty. |
| `modules` | array of strings | Import module names in which a banned import is recognised. |
| `shell_commands` | array of strings | Commands followed by a duration in string literals. |
| `blood_names` | array of strings | Exact banned Blood names such as `Clock.Live`. |
| `allowlist` | string | Backlog file path relative to the checked root. |
| `max_matches` | non-negative integer | Candidate-search cap before a truncated search becomes an error. |

- **GREP-3.1.3-RULE-005** The parser MUST reject unknown fields and missing
  required fields. The bounds above are defaults, not limits that may silently
  drop input.

## R4. Candidate completeness

- **GREP-3.1.3-RULE-006** The checker MUST perform an ordinary code-search for
  each banned call and for the first segment of each Blood name, using the
  checked root, ordinary traversal and ignore rules, and the search size cap.
  Untracked files and ignored files therefore behave as in ordinary search;
  ignored content is not certified. Outside a git repository, hidden files are
  by default not searched and not certified either. A whitelist in an ignore
  file, such as `!.hidden.rs` in `.ignore`, brings a hidden file back. Names beginning `._` are excluded as
  macOS metadata.
- **GREP-3.1.3-RULE-007** Only Rust (`.rs`) and Blood (`.blood`) candidates
  MUST be scanned. Any candidate truncation, lower-bound-only count, oversized
  skipped source file, inability to read a candidate, or invalid Rust token
  stream MUST fail the check instead of issuing a partial pass. A larger
  `max_matches` may be requested; truncation may never be ignored.

## R5. Rust semantics

- **GREP-3.1.3-RULE-008** A Rust file counts wholly as test code if a path
  directory component is `tests`, or its filename is `tests.rs`, `test.rs`, or
  ends `_test.rs`/`_tests.rs`. Otherwise only test-attributed items are test
  code, including `#[test]`, `#[tokio::test(...)]`, `#[cfg(test)]` and
  `#[cfg(all/any(...test...))]`. Rust doc attributes are not code for this
  purpose. Inside `all(...)` or `any(...)` the word `test` is enough, so an item
  under `#[cfg(all(not(test), unix))]` counts as test code too. Non-test code
  must not be flagged merely because it defines or calls a same-named injected
  clock method.
- **GREP-3.1.3-RULE-009** A call to a name in `calls` in test code MUST be
  reported, including calls split across lines. A method call (preceded by `.`)
  and a function definition (preceded by `fn`) MUST NOT be treated as that
  banned free function call. An import of a banned name under a module in
  `modules` in a test region MUST be reported. `use ... banned as alias`
  aliases MUST be collected throughout the file and may be reported when called
  from a test, including when the import itself is outside the test region;
  qualified names from unrelated modules MUST NOT be reported as aliases.
  A call with type arguments (`sleep::<T>(1)`), a raw identifier (`r#sleep(1)`)
  and a function passed as a value (`run(sleep)`) are not recognised (R9).

## R6. Strings and Blood semantics

- **GREP-3.1.3-RULE-010** For each configured shell command in a test string
  literal, the checker MUST recognise the command, followed by white space and a
  duration. The character before the command MUST NOT be a letter, a digit, `_`,
  `.` or `-`, except that the escapes `\n` and `\t` are script separators. A `/`
  is allowed, so `/bin/sleep 5` is found. The scanner sees only the candidate
  files of RULE-006, and that search does not look for shell commands (R9). The duration may start with one
  backslash, then one quote, then one full stop. The next character MUST be an
  ASCII digit, `$` or a backtick. The finding MUST name the source location of the command,
  including subsequent literal lines. This is a constrained heuristic, not a
  shell parser.
- **GREP-3.1.3-RULE-011** Blood names MUST be matched with non-word boundaries.
  A call in `calls` MUST be recognised alone and after an effect. An effect is
  the part of a `blood_names` entry before its first full stop. It is compared
  as a suffix, so with `Clock.Live` the call `MyClock.sleep(5)` is found too.
  Text after the first `//` of a line MUST be ignored. This includes a `//`
  inside a string, so a name after `"http://x"` is not found (R9). Only files
  named `test_*.blood` or containing a line whose trimmed start is `test "`
  are test code; production Blood files MUST NOT be flagged.

## R7. Allow-list and results

The allow-list consists of blank lines, `#` comments, and records of
`count<TAB>path<TAB>trimmed source line`. Repeated `(path, text)` records sum
their counts. Each finding consumes one matching allowance; a leftover positive
count is stale.

- **GREP-3.1.3-RULE-012** A missing allow-list file MUST be treated as an empty
  allow-list; a different read error MUST fail. The result MUST pass only if
  there are both no unallowed findings and no stale allowances. Every new
  finding MUST be written to stderr as `path:line: message: source text`; every
  stale allowance MUST be written to stderr as
  `allow-list: stale entry (N more than found), remove it: path: source text`.
  A new finding or stale entry MUST fail with `name: FAIL. advice` and exit 2.
- **GREP-3.1.3-RULE-013** A passing result MUST write
  `name: ok (found allow-listed backlog lines)` to stdout and exit 0. The
  `found` number is all candidate findings before allowance, not only new
  findings. There is no JSON report in this mode.

## R8. Validation

Run the real binary tests, not a mock scanner:

```sh
fresh-target cargo test --locked -p terraphim_grep --test rule_check
```

The tests exercise flags and imports, aliases, comments, multiline calls, test
attribute regions, Blood tests, allow-list counts and staleness, untracked and
ignored files, truncation, oversize files and tokenisation refusal. The CLI
source anchors are `src/main.rs::run_rule` and `src/rule_check.rs::check_rule`;
test and helper anchors are named in the appendix below.

Executed on macOS arm64 on 2026-12-29: the command above compiled the pinned
worktree and reported 15 rule-check tests passed, 0 failed (test execution
3.35 s). Existing 3.1.3 source/test/probe integrity remains validated separately
by `python3 scripts/check_terraphim_grep_spec.py` (832 lines, 115 requirements,
0 errors).

## R9. Open questions and known defects

- This interface is merged on `a170e08d` but has not been assigned a new
  release version. Its status is intentionally split from released 3.1.3.
- Shell matching is deliberately bounded and heuristic; it is not equivalent
  to shell syntax analysis. Adding more accepted shell command spellings is a
  new contract change, not an automatic compatibility requirement.
- Three spellings pass the check: `sleep::<T>(1)`, `r#sleep(1)`, and a banned
  Blood name after a string that holds `//`. The check can then pass although a
  test uses the real clock.
- The candidate search uses `calls` and `blood_names`, not `shell_commands`
  (`src/rule_check.rs::candidates`). With `calls: ["pause"]` and
  `shell_commands: ["sleep"]`, a test file that holds `"/bin/sleep 5"` and not
  the word `pause` is never scanned, and the check passes. Until this changes,
  a rule is safe only if each shell command is a name in `calls` too.
- `modules` uses module-name matching in import paths. It is not a Rust crate
  resolver; macro expansion, re-export provenance and dynamic dispatch are out
  of scope. The supplement records the token behaviour, not semantic analysis.

## Appendix R. Traceability

| Requirement | Implementation | Evidence | Status |
|---|---|---|---|
| RULE-001 | `src/main.rs::Args::rule`, `decide` | `src/main.rs::Args::rule` | Inspected |
| RULE-002 | `src/main.rs::run_rule` | `src/main.rs::run_rule`, `src/rule_check.rs::check_rule` | Inspected |
| RULE-003 | `src/main.rs::run_rule` (`not(code-search)`) | `src/main.rs` | Inspected |
| RULE-004 | `src/rule_check.rs::check_rule`, `read_allowlist` | `tests/rule_check.rs::a_missing_rule_fails_the_check` (missing rule); other failure branches inspected | Partially tested |
| RULE-005 | `src/rule_check.rs::Rule` | `tests/rule_check.rs::an_incomplete_search_fails_the_check` (default); field rejection inspected | Partially tested |
| RULE-006 | `src/rule_check.rs::candidates`, `is_source` | `tests/rule_check.rs::untracked_files_are_checked_and_ignored_ones_are_not` | Tested |
| RULE-007 | `src/rule_check.rs::candidates`, `check_rule` | `tests/rule_check.rs::an_incomplete_search_fails_the_check`, `a_file_too_large_to_search_fails_the_check`, `a_file_that_does_not_tokenise_fails_the_check` | Tested |
| RULE-008 | `src/rule_check.rs::is_test_path`, `is_test_attribute`, `mark_test_items`, `without_docs` | `tests/rule_check.rs::production_code_is_checked_only_inside_test_items` | Tested |
| RULE-009 | `src/rule_check.rs::scan_rust` | `tests/rule_check.rs::flags_each_call_and_import_spelling`, `flags_a_renamed_import_split_over_lines`, `flags_an_alias_imported_outside_the_test_region`, `accepts_clock_methods_comments_and_strings` | Tested |
| RULE-010 | `src/rule_check.rs::shell_sleeps` | `tests/rule_check.rs::flags_shell_sleeps_in_string_literals` | Tested |
| RULE-011 | `src/rule_check.rs::scan_blood` | `tests/rule_check.rs::flags_live_clock_and_sleeps_in_blood_tests_only` | Tested |
| RULE-012 | `src/rule_check.rs::RuleReport::passed`, `src/main.rs::run_rule` | `tests/rule_check.rs::allow_list_admits_the_backlog_and_nothing_more` | Tested |
| RULE-013 | `src/rule_check.rs::RuleReport`, `src/main.rs::run_rule` | `src/main.rs::run_rule`, `src/rule_check.rs::check_rule` | Inspected |

In the table, `RULE-NNN` abbreviates the full prefix
`GREP-3.1.3-RULE-NNN`; every full ID is defined exactly once above.
