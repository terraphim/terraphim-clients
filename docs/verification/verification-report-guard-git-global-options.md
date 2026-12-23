# Verification Report: terraphim/terraphim-clients#658 — guard flag-separated destructive git commands

**Status:** Complete; pre-merge evidence captured, independent final review PASS.
**Branch:** `task/658-guard-git-global-options` (worktree `/Users/alex/projects/terraphim/terraphim-clients-wt658`, base `gitea/main` @ `f8dfa8e8`).
**Code head:** `86669c3a` (five commits from `f8dfa8e8`; validation was run on the identical code tree at `9375f9a2` before commit-message wording was normalised to cite #658).
**Date:** 2026-12-21
**Issue:** [terraphim/terraphim-clients#658](https://git.terraphim.cloud/terraphim/terraphim-clients/issues/658)
**Scope:** Harden `terraphim-agent guard` so Git global options placed before the subcommand (for example `git -C <dir> reset --hard HEAD`) cannot bypass destructive-command detection or allowlist boundaries; add regression tests.
**No dependency changes:** `Cargo.toml` and `Cargo.lock` are untouched.

---

## 1. Changes

Files changed:

- `crates/terraphim_agent/src/guard_patterns.rs`
- `crates/terraphim_agent/tests/guard_priority.rs`
- `docs/verification/verification-report-guard-git-global-options.md` (this report)

Summary:

- Parse Git global options before the subcommand for both destructive checks and head-only allowlist concepts: `-C`, `-c`, `--git-dir`, `--work-tree`, `--namespace`, `--config-env`, `--super-prefix`, `--attr-source`, `--exec-path`, in attached and separate forms.
- Canonicalise Git invocations for destructive dictionary matching and allowlist matching without joining quoted arguments into false patterns; canonical dictionary hits must be anchored at the start of the canonical command.
- Detect destructive reset (`--hard`, `--merge` and unambiguous abbreviations), forced or `--no-dry-run` clean (including abbreviations), unconditional force push, `checkout ... --`, `commit/push ... --no-verify`, and restore/worktree combinations.
- Inspect shell wrappers and nested forms: assignments, `env` (including `-S` split strings with trailing argv and clustered flags such as `-iS`), `command`, `sudo`, `nice`, `nohup`, `setsid`, `time`, `exec`, `timeout`, shell `-c` with options and `--`, `eval --`, `$()`, backticks, `<()` / `>()` outside quotes, and shell here-strings (`<<<` with or without a space).
- Keep suspicious wrappers such as `sudo` and `ssh` at the suspicious stage (sandbox), never downgraded to allow. Keep wrapped safe Git operations (`push --force-with-lease`, `restore --staged`, dry-run clean, branch creation) allowed through the canonical concept check.
- Preserve non-executing quoted forms (`echo '$(...)'`, `echo "<( ... )"`, quoted here-string arguments) as allowed.
- Permit the `--force-with-lease=<ref>` spelling, reject clustered allowlist flags (`restore --staged -SW`, `push --force-with-lease -fu`), and reject abbreviated restore/worktree flags.

## 2. Acceptance criteria and evidence

| Criterion | Result | Evidence |
|---|---|---|
| `guard --json` blocks flag-separated destructive Git commands (`-C`, attached `-C<dir>`, `-c`, `--git-dir=...`, `--work-tree=...`, other global options) | Pass | Unit tests in `guard_patterns::tests`; 12 `guard_priority` integration tests; direct CLI probes |
| Shape checks recognise unconditional force pushes, reset `--hard` / `--merge`, forced clean, checkout `--`, no-verify, restore/worktree forms | Pass | Unit tests plus CLI probes over direct and wrapped invocations |
| Safe reset/status/conditional force-push/dry-run/branch-create/unstage forms remain allowed | Pass | Safe matrix in unit tests; wrapped safe operations probed and compared with base `f8dfa8e8` |
| Chained commands and suspicious wrappers cannot be exempted to allow | Pass | `guard_priority` tests; suspicious wrapper probes return `sandbox` |
| Regression tests cover the new behaviour | Pass | `guard_patterns::tests` expanded; `guard_priority.rs` updated |

## 3. Commands and results

Run in `/Users/alex/projects/terraphim/terraphim-clients-wt658`:

- `cargo fmt --check` — clean.
- `cargo test -p terraphim_agent --locked --lib guard_patterns::tests` — 72 passed, 0 failed.
- `cargo test -p terraphim_agent --locked --test guard_priority` — 12 passed, 0 failed.
- `cargo test -p terraphim_agent --locked --lib -- --skip perf_gate::tests::the_warm_up_starts_the_binary_and_refuses_one_that_fails --skip perf_gate::tests::a_measured_scenario_keeps_every_sample_in_run_order` — 467 passed, 0 failed, 2 filtered.
- `cargo test -p terraphim_agent --locked --test hook_safety --test hook_guard_fail_closed --test ci_guards` — 11, 6 and 34 passed respectively, 0 failed.
- `cargo clippy -p terraphim_agent --locked --all-targets --no-deps -- -D warnings` — clean.
- `cargo build -p terraphim_agent --bin terraphim-agent --locked` — clean; binary used for direct CLI probes.
- `git diff --name-only f8dfa8e8..HEAD` — only the two permitted source/test files plus this report; no manifest or lockfile changes.

Environment caveats:

- Two pre-existing `perf_gate` library tests fail on this macOS host because `/bin/true` and `/bin/false` do not exist; they are unrelated to this change and were excluded from the full library run above.
- Workspace-wide `cargo clippy --workspace --all-targets -- -D warnings` still fails on pre-existing dead-code warnings in `terraphim_grep`; the changed crate passes `--no-deps -D warnings`.

## 4. Direct CLI decision probes

Representative decisions from `./target/debug/terraphim-agent guard --json`:

Blocked:

- `git -C /tmp/repo reset --hard HEAD`, `git -C/tmp/repo reset --hard`, `git -c core.hooksPath=/dev/null reset --hard HEAD`, `git --git-dir=/tmp/repo/.git reset --hard HEAD`
- `git -C /tmp/repo clean -fd`, `git -C /tmp/repo clean --no-d`, `git clean --for`
- `git -C /tmp/repo push --force origin main`, `git -C /tmp/repo push --force-with-lease -fu origin main`
- `git -C /tmp/repo restore --staged --work f.txt`, `git -C /tmp/repo restore --staged -SW f.txt`
- `git commit -m x --no-verify`, `git -C /tmp/repo checkout HEAD -- file.txt`
- `echo "$(git -C /tmp/repo reset --hard HEAD)"`, backtick-substitution equivalent, `cat <(git -C /tmp/repo reset --hard HEAD)`
- `env -S 'git -C /tmp/repo' reset --hard HEAD`, `env -iS 'git -C /tmp/repo reset --hard HEAD'`, `env -S 'sh -c' 'git -C /tmp/repo reset --hard HEAD'`
- `bash -c -- 'git -C /tmp/repo reset --hard HEAD'`, `bash -c -x 'git -C /tmp/repo reset --hard HEAD'`, `bash<<<'git -C /tmp/repo reset --hard HEAD'`
- `eval -- 'git -C /tmp/repo reset --hard HEAD'`, nested double-substitution form

Allowed:

- `git -C /tmp/repo reset --soft HEAD`, `git -C /tmp/repo reset --mi HEAD`, `git -C /tmp/repo status`
- `git -C /tmp/repo push --force-with-lease origin main`, `git push --force-with-lease=main origin main`
- `git -C /tmp/repo clean -n`, `git -C /tmp/repo clean -nd`, `git -C /tmp/repo checkout -b topic`, `git -C /tmp/repo restore --staged file.txt`
- `echo git -C /tmp/repo reset --hard HEAD`, `echo '$(git -C /tmp/repo reset --hard HEAD)'`, `echo "<(git -C /tmp/repo reset --hard HEAD)"`, `echo 'bash<<<git -C /tmp/repo reset --hard HEAD'`
- Wrapped safe forms: `env -S 'git -C /tmp/repo push --force-with-lease origin main'`, `env git -C /tmp/repo restore --staged file.txt`, `eval -- 'git -C /tmp/repo restore --staged file.txt'`, `bash -c -- 'git -C /tmp/repo push --force-with-lease origin main'`, `bash<<<'git -C /tmp/repo restore --staged file.txt'`, `command git -C /tmp/repo restore --staged file.txt`, `time git -C /tmp/repo restore --staged file.txt`, `nice -n 5 git -C /tmp/repo restore --staged file.txt`
- `git -C /tmp/repo log -- 'git' 'reset' '--hard'`, `git -C /tmp/repo commit -m 'safe' -- 'git' 'clean' '-f'` (quoted-argument false-positive regression fixed)
- `git commit -m '--no-verify'`, `git -C /tmp/repo push origin main -o --no-verify` (flag consumed as an option value)

Suspicious stage (sandbox, never allow):

- `sudo git -C /tmp/repo checkout -b topic`
- `sudo git -C /tmp/repo restore --staged f.txt`
- `sudo -u git git -C /tmp/repo restore --staged f.txt`
- `ssh host git -C /tmp/repo restore --staged f.txt`

## 5. Independent reviews

Review history during implementation:

1. Initial verifier review found prefix, abbreviated reset/clean, clustered allowlist flag and substitution gaps; remediated.
2. Second review found non-Git allowlist, quoted/nested substitution, decoy wrapper value and restore/clean abbreviation gaps; remediated.
3. Third review found quoted `)` substitution, shell option ordering, wrapper option value and clean abbreviation gaps; remediated.
4. Fourth review verified the core fixes but found `env -S` trailing argv/cluster gaps, shell `-c --` gaps, no-space here-string, `eval --`, and canonical re-joining false positives; remediated.
5. Fifth review confirmed all the above fixed but found wrapped safe `push --force-with-lease` and `restore --staged` were blocked by the canonical dictionary path; remediated with `canonical_git_is_allowlisted`.
6. Final focused review at the resulting code state: **PASS**, no blocking findings; all safe wrapper probes at least as permissive as base and destructive variants still blocked. Reviewed tree became `86669c3a` after commit-message wording normalisation only.

## 6. Known limitations and follow-up

- The guard is a best-effort lexical/parsed safety boundary. Dynamically constructed shell execution through arbitrary pipelines, `xargs` or stdin redirection is not modelled; out of scope for this fix.
- The live installed `~/.grok/bin/terraphim-agent` is version `1.21.22`, while this workspace source is `3.1.0`. This change fixes the source; it does **not** claim the live MiniMax PreToolUse hook is upgraded until a rebuilt binary is installed.
- Pre-existing guard gaps remain outside this change: `git commit -n` is a synonym for `--no-verify` but is not blocked; literal dictionary matching still has pre-existing false positives on raw quoted text such as a quoted `git reset --hard` argument to `git log`.
- Pre-existing repo-wide clippy warnings in `terraphim_grep` and macOS `perf_gate` fixture assumptions remain unchanged.

## 7. Rollback

Revert the five commits from `f8dfa8e8..86669c3a` (or this report's commit if already merged), then rerun `cargo test -p terraphim_agent --locked --lib guard_patterns::tests` and `cargo test -p terraphim_agent --locked --test guard_priority`. No data migrations, config changes or dependency updates are involved.
