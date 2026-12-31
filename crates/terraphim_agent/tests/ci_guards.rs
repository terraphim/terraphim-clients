//! Repository guards that must run in CI.
//!
//! These are Rust tests rather than shell steps because the Gitea runner
//! enforces a program allowlist on workflow steps:
//!
//! ```text
//! runner error: policy rejected command:
//!   program `scripts/tests/publish-gate-test.sh` is not on the allowlist
//! ```
//!
//! Every other terraphim repo's `native-ci` runs `cargo` and nothing else. A
//! test binary invoked by `cargo test` is allowlisted, and spawning tools from
//! inside it is fine -- `packaged_install_graph_regression` already runs
//! `cargo package` this way. Refs #118.

#[cfg(target_os = "linux")]
#[path = "support/server_process.rs"]
mod server_process;
#[cfg(target_os = "linux")]
use server_process::ExitWatch;

use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Child;
use std::process::Command;
#[cfg(target_os = "linux")]
use std::time::Duration;

fn workspace_root() -> PathBuf {
    // CARGO_MANIFEST_DIR is crates/terraphim_agent
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

/// The one tolerated duplicate: terraphim_automata 2.x, which reaches the graph
/// only through terraphim_lsp_core 2.0.0, a non-optional dependency of
/// terraphim_tools 0.2.0 and still of 0.3.0 (the MCP server's tool registry,
/// terraphim-ai#3633).
/// terraphim-ai's own lock carries the same 1.x and 2.x pair. No terraphim_*
/// type crosses between the two copies: terraphim_tools uses lsp_core only
/// inside its `kg_analyse` tool. Delete this exception when the workspace moves
/// to terraphim_automata 2.x or terraphim_tools drops the 1.x line.
fn is_known_automata_major_split(dupes: &[&str]) -> bool {
    let automata: Vec<&&str> = dupes
        .iter()
        .filter(|l| l.starts_with("terraphim_automata v"))
        .collect();
    let from_registry = |major: &str| {
        automata
            .iter()
            .filter(|l| {
                l.starts_with(&format!("terraphim_automata v{major}."))
                    && l.contains("(registry `terraphim`)")
            })
            .count()
            == 1
    };
    automata.len() == 2 && from_registry("1") && from_registry("2")
}

/// No `terraphim_*` crate may appear at more than one version or source.
///
/// Two copies of a crate mean two copies of its types, which the compiler
/// reports as `expected terraphim_config::ConfigState, found ConfigState` --
/// indistinguishable from a bug in the calling code, and the reason #112 and
/// #118 each cost hours. Fail here, with the crate named.
///
/// Third-party duplicates are ignored: they are normal in a graph this size and
/// nothing in this repo can resolve them.
#[test]
fn no_duplicate_terraphim_crates() {
    let root = workspace_root();
    let out = Command::new(env!("CARGO"))
        .args(["tree", "--workspace", "--all-features", "--duplicates"])
        .current_dir(&root)
        .output()
        .expect("run cargo tree");

    assert!(
        out.status.success(),
        "`cargo tree --duplicates` failed ({}); this is an environment problem, \
         not a duplicate, and is not being treated as a pass:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr),
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut dupes: Vec<&str> = stdout
        .lines()
        .map(str::trim_end)
        .filter(|l| l.starts_with("terraphim") && l.contains(" v"))
        .collect();
    dupes.sort_unstable();
    dupes.dedup();
    if is_known_automata_major_split(&dupes) {
        dupes.retain(|l| !l.starts_with("terraphim_automata v"));
    }

    assert!(
        dupes.is_empty(),
        "terraphim crates resolved at more than one version:\n  {}\n\n\
         Every terraphim_* dependency must resolve to a single version from the \
         Gitea registry. A crates.io copy creeps in when a dependency names a \
         version the [patch.crates-io] entry does not satisfy (an exact `=x.y.z` \
         pin does not satisfy a `^x.y.w` requirement, and cargo falls back to \
         crates.io silently), or when a manifest omits `registry = \"terraphim\"`. \
         Run `cargo tree -i <crate>@<version>` to find the offender.",
        dupes.join("\n  "),
    );
}

/// The native lane's pinned coverage toolchain (`.gitea/workflows/
/// native-ci.yml`: `cargo install <tool> --version <v> --locked`) must match
/// the locally-installed `cargo-llvm-cov` and `cargo-nextest`.
///
/// #342 removed the GitHub coverage lane (and its `taiki-e/install-action`
/// `tool:` block), so the native install pins are the single source of
/// truth. The pins matter because `cargo install` silently skips
/// reinstalling when the runner already carries the same version (run 36153:
/// "Ignored package `cargo-llvm-cov v0.8.5` is already installed") and an
/// unpinned install drifts on every upstream release (run 522: image 0.9.1
/// vs pin 0.8.5) — either way lcov can come from a different
/// rustc-instrumentation ABI than intended. This guard fails closed: if the
/// pins disappear from native-ci.yml it panics rather than letting the
/// toolchain float. Refs #313 (original drift-test rationale), #342 (GH lane
/// removal).
#[test]
fn coverage_tool_pinning_matches_local_toolchain() {
    let root = workspace_root();

    // Canonical pin site: the native lane's pinned install steps.
    let native_ci = root.join(".gitea/workflows/native-ci.yml");
    assert!(native_ci.is_file(), "missing {}", native_ci.display());
    let native_text = std::fs::read_to_string(&native_ci).expect("read native-ci.yml");

    let pinned_cov = native_ci_install_pin(&native_text, "cargo-llvm-cov");
    let pinned_nextest = native_ci_install_pin(&native_text, "cargo-nextest");

    // Resolve the locally-installed versions.
    let cov_out = Command::new(env!("CARGO"))
        .args(["llvm-cov", "--version"])
        .output()
        .expect("run cargo llvm-cov --version");
    assert!(
        cov_out.status.success(),
        "cargo llvm-cov --version failed ({}):\n{}",
        cov_out.status,
        String::from_utf8_lossy(&cov_out.stderr),
    );
    let local_cov = String::from_utf8_lossy(&cov_out.stdout)
        .trim()
        .trim_start_matches("cargo-llvm-cov ")
        .trim()
        .to_string();

    let nextest_out = Command::new("cargo-nextest")
        .args(["--version"])
        .output()
        .expect("run cargo-nextest --version");
    let local_nextest = if nextest_out.status.success() {
        String::from_utf8_lossy(&nextest_out.stdout)
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("")
            .trim_start_matches('v')
            .to_string()
    } else {
        // cargo nextest --version is also valid.
        let nextest_alt = Command::new(env!("CARGO"))
            .args(["nextest", "--version"])
            .output()
            .expect("run cargo nextest --version");
        assert!(
            nextest_alt.status.success(),
            "cargo nextest --version failed ({}):\n{}",
            nextest_alt.status,
            String::from_utf8_lossy(&nextest_alt.stderr),
        );
        String::from_utf8_lossy(&nextest_alt.stdout)
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("")
            .trim_start_matches('v')
            .to_string()
    };

    assert_toolchain_matches(
        "cargo-llvm-cov",
        &local_cov,
        pinned_cov,
        strict_toolchain_required(),
    );
    assert_toolchain_matches(
        "cargo-nextest",
        &local_nextest,
        pinned_nextest,
        strict_toolchain_required(),
    );
}

/// Whether a local-toolchain drift must fail the guard.
///
/// The drift matters for the coverage lane's rustc-instrumentation ABI, but a
/// developer whose machine carries a different patch release of the tool is not
/// a repository defect: failing there made `cargo test` red for reasons the
/// diff cannot cause. CI keeps the strict check by exporting
/// `TERRAPHIM_STRICT_TOOLCHAIN=1` in the lane that runs this guard with the
/// pinned tools first on `PATH`; elsewhere the drift is reported, not fatal.
/// Refs #497, #313, #342.
fn strict_toolchain_required() -> bool {
    std::env::var("TERRAPHIM_STRICT_TOOLCHAIN").as_deref() == Ok("1")
}

/// Compare the installed tool version with the workflow pin.
///
/// In strict mode a mismatch fails the guard. Otherwise the mismatch is
/// reported, so the developer sees the drift and the reason without the whole
/// suite going red.
fn assert_toolchain_matches(tool: &str, local: &str, pinned: &str, strict: bool) {
    if local == pinned {
        return;
    }
    let message = format!(
        "{tool} version drift: local toolchain has {local}, but \
         .gitea/workflows/native-ci.yml pins {pinned}. Bump the native-ci.yml \
         `--version` pin (or align the local install) so the coverage lane and \
         local runs use the same rustc-instrumentation ABI. Refs #313, #342, #497."
    );
    if strict {
        panic!("{message}");
    }
    println!("warning: {message}");
}

/// Extract the pinned `--version` of `tool` from its `cargo install` line in
/// `.gitea/workflows/native-ci.yml`.
///
/// Contract (enforced fail-closed), one line of the shape:
/// ```text
/// run: cargo install <tool> --version <semver> --locked
/// ```
///
/// # Panics
/// - no `cargo install <tool>` line exists (the coverage toolchain is
///   unpinned)
/// - the line has no `--version <value>` or no `--locked`
/// - the version value does not start with an ASCII digit
/// - two install lines for `<tool>` carry different versions
fn native_ci_install_pin<'t>(text: &'t str, tool: &str) -> &'t str {
    let install_prefix = format!("cargo install {tool}");
    let mut pins = std::collections::HashSet::new();

    for raw_line in text.lines() {
        let mut line = raw_line.trim_start();
        // Steps carry the command behind a YAML `run:` key (possibly a
        // block scalar), so accept an optional `run:` prefix. Both
        // `run: cargo install ...` and a bare `cargo install ...` line
        // inside a block scalar match the contract.
        if let Some(rest) = line.strip_prefix("run:") {
            line = rest.trim_start();
        }
        // The native runner checks one shell command per line. Its coverage
        // wrapper verifies the installed binary before invoking the pinned command.
        if let Some(rest) = line.strip_prefix("bash ./scripts/ci/ensure-coverage-tool.sh ") {
            line = rest.trim_start();
        }
        let Some(rest) = line.strip_prefix(&install_prefix) else {
            continue;
        };
        // Token boundary: `cargo install cargo-llvm-cov` must not match a
        // `cargo-llvm-coverage` line (and vice versa).
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }

        let mut version: Option<&str> = None;
        let mut locked = false;
        let mut tokens = line.split_whitespace();
        while let Some(token) = tokens.next() {
            match token {
                "--version" => version = tokens.next(),
                "--locked" => locked = true,
                _ => {}
            }
        }
        let version = version.unwrap_or_else(|| {
            panic!(
                "native-ci.yml install line for `{tool}` has no `--version \
                 <value>`; expected `run: cargo install {tool} --version \
                 <semver> --locked`; got: {line}"
            )
        });
        if !version.starts_with(|c: char| c.is_ascii_digit()) {
            panic!(
                "native-ci.yml install line for `{tool}` has a non-numeric \
                 `--version {version}`; expected a semver pin; got: {line}"
            );
        }
        if !locked {
            panic!(
                "native-ci.yml install line for `{tool}` has no `--locked`; \
                 the pin must be `--locked` so the install is reproducible; \
                 got: {line}"
            );
        }
        pins.insert(version);
    }

    match pins.len() {
        0 => panic!(
            "native-ci.yml has no pinned `cargo install {tool}` line; the \
             coverage toolchain is unpinned — expected `run: cargo install \
             {tool} --version <semver> --locked`"
        ),
        1 => pins.into_iter().next().unwrap(),
        _ => {
            let mut sorted: Vec<&str> = pins.into_iter().collect();
            sorted.sort_unstable();
            panic!(
                "native-ci.yml pins `{tool}` at multiple versions: \
                 {sorted:?}; keep exactly one pinned install line per tool"
            );
        }
    }
}

#[cfg(test)]
mod coverage_pin_parser_tests {
    use super::native_ci_install_pin;

    // The parser trim-starts every line, so fixtures need no YAML indent.
    const HAPPY: &str = "- name: Install cargo-llvm-cov (pinned)\n\
                         run: cargo install cargo-llvm-cov --version 0.8.5 --locked\n\
                         - name: Install cargo-nextest (pinned)\n\
                         run: cargo install cargo-nextest --version 0.9.144 --locked\n";

    #[test]
    fn install_pin_happy_path() {
        assert_eq!(native_ci_install_pin(HAPPY, "cargo-llvm-cov"), "0.8.5");
        assert_eq!(native_ci_install_pin(HAPPY, "cargo-nextest"), "0.9.144");
    }

    #[test]
    #[should_panic(expected = "coverage toolchain is unpinned")]
    fn install_pin_missing_tool() {
        native_ci_install_pin(HAPPY, "cargo-tarpaulin");
    }

    #[test]
    #[should_panic(expected = "no `--version <value>`")]
    fn install_pin_requires_version() {
        native_ci_install_pin(
            "run: cargo install cargo-llvm-cov --locked\n",
            "cargo-llvm-cov",
        );
    }

    #[test]
    #[should_panic(expected = "no `--locked`")]
    fn install_pin_requires_locked() {
        native_ci_install_pin(
            "run: cargo install cargo-llvm-cov --version 0.8.5\n",
            "cargo-llvm-cov",
        );
    }

    #[test]
    #[should_panic(expected = "non-numeric")]
    fn install_pin_rejects_non_numeric_version() {
        native_ci_install_pin(
            "run: cargo install cargo-llvm-cov --version latest --locked\n",
            "cargo-llvm-cov",
        );
    }

    #[test]
    #[should_panic(expected = "multiple versions")]
    fn install_pin_rejects_divergent_duplicates() {
        let text = "run: cargo install cargo-llvm-cov --version 0.8.5 --locked\n\
                    run: cargo install cargo-llvm-cov --version 0.9.0 --locked\n";
        native_ci_install_pin(text, "cargo-llvm-cov");
    }

    #[test]
    fn install_pin_allows_identical_duplicates() {
        let text = "run: cargo install cargo-llvm-cov --version 0.8.5 --locked\n\
                    run: cargo install cargo-llvm-cov --version 0.8.5 --locked\n";
        assert_eq!(native_ci_install_pin(text, "cargo-llvm-cov"), "0.8.5");
    }

    #[test]
    #[should_panic(expected = "coverage toolchain is unpinned")]
    fn install_pin_token_boundary() {
        // `cargo-llvm-coverage` must not satisfy a `cargo-llvm-cov` query.
        let text = "run: cargo install cargo-llvm-coverage --version 1.0.0 --locked\n";
        native_ci_install_pin(text, "cargo-llvm-cov");
    }

    #[test]
    fn install_pin_accepts_single_line_verified_install() {
        let line = "bash ./scripts/ci/ensure-coverage-tool.sh cargo install cargo-nextest --version 0.9.144 --locked";
        assert_eq!(native_ci_install_pin(line, "cargo-nextest"), "0.9.144");
    }

    #[test]
    fn install_pin_accepts_block_scalar_line() {
        // Inside a `run: |` block the command line carries no `run:` key.
        let text = "run: |\n  cargo install cargo-llvm-cov --version 0.8.5 --locked\n";
        assert_eq!(native_ci_install_pin(text, "cargo-llvm-cov"), "0.8.5");
    }
}

/// The native-ci lanes whose cargo resolves the private `terraphim` registry
/// must conditionally alias
/// `CARGO_REGISTRIES_TERRAPHIM_TOKEN="Bearer $GITEA_TOKEN"`.
///
/// Whether `$GITEA_TOKEN` reaches a step shell is runner-dependent (#335):
/// host-mode runners inherit it, but the Firecracker-VM runners POST each
/// step as `{code, working_dir}` with no env payload (vm_executor), so the
/// alias expands to `Bearer ` (empty) and the Gitea sparse registry answers
/// `401 Failed to authenticate user` (runs #541/#542; main red 09-19..09-24).
/// The canonical wiring is therefore the first line of the lane's run block:
///
/// ```text
/// test -z "$GITEA_TOKEN" || export CARGO_REGISTRIES_TERRAPHIM_TOKEN="Bearer $GITEA_TOKEN"
/// <guarded cargo command>
/// ```
///
/// Host runners export the alias; VM runners skip it and cargo falls back to
/// the baked CARGO_HOME credentials.toml, which carries a scheme-qualified
/// token (this is what made runs #527/#529 green and keeps build lanes
/// fetching registry crates). `test` and `export` are both on the runner
/// command-policy allowlist, and the export persists to the cargo line in
/// the same step shell.
///
/// The alias must reference the runner-inherited `$GITEA_TOKEN` shell
/// variable: no literal token, no `${{ secrets.* }}` expression, and no
/// credentials.toml writing may appear in the workflow shell text. The alias
/// must stay scoped to exactly the lanes that need it: the broad
/// `--workspace --all-targets` lane and the coverage lane - the two that build
/// the workspace and therefore resolve the private registry. The alias value
/// must
/// carry the HTTP authentication scheme: the Gitea sparse registry rejects a
/// (PR #332 CI run 33980 / web run 538, job 68643); the raw-token form
/// `CARGO_REGISTRIES_TERRAPHIM_TOKEN="$GITEA_TOKEN"` is a regression, and
/// so is the unconditional leading-assignment form
/// `CARGO_REGISTRIES_TERRAPHIM_TOKEN="Bearer $GITEA_TOKEN"` (empty
/// expansion on VM runners, #335).
const NATIVE_CI_TOKEN_ALIAS: &str = "CARGO_REGISTRIES_TERRAPHIM_TOKEN=\"Bearer $GITEA_TOKEN\"";
const NATIVE_CI_TOKEN_RAW_ALIAS: &str = "CARGO_REGISTRIES_TERRAPHIM_TOKEN=\"$GITEA_TOKEN\"";
const NATIVE_CI_TOKEN_CONDITIONAL: &str =
    "test -z \"$GITEA_TOKEN\" || export CARGO_REGISTRIES_TERRAPHIM_TOKEN=\"Bearer $GITEA_TOKEN\"";
const NATIVE_CI_TOKEN_GUARDED_COMMANDS: [&str; 3] = [
    "cargo test --workspace --all-targets",
    "cargo llvm-cov nextest --workspace --all-targets",
    "bash ./scripts/checklist-journey.sh --clean-target",
];

/// The nearest preceding non-comment, non-empty line of `lines[idx]`.
fn previous_shell_line<'a>(lines: &[&'a str], idx: usize) -> Option<&'a str> {
    lines[..idx]
        .iter()
        .rev()
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && !l.starts_with('#'))
}

/// Validate the CARGO_REGISTRIES_TERRAPHIM_TOKEN wiring of native-ci.yml
/// text. Returns Err with a diagnostic on the first violation.
fn validate_native_ci_token_aliases(text: &str) -> Result<(), String> {
    let lines: Vec<&str> = text.lines().collect();
    for command in NATIVE_CI_TOKEN_GUARDED_COMMANDS {
        let mut matched = 0usize;
        for (idx, line) in lines.iter().enumerate() {
            if !line.contains(command) || line.trim_start().starts_with('#') {
                continue;
            }
            matched += 1;
            if line.contains(NATIVE_CI_TOKEN_RAW_ALIAS) {
                return Err(format!(
                    "native-ci.yml lane `{command}` uses the raw-token alias \
                     {NATIVE_CI_TOKEN_RAW_ALIAS}: the Gitea sparse registry \
                     rejects a token without an authentication scheme (HTTP \
                     401, PR #332 run 33980 / job 68643). The value must be \
                     exactly \"Bearer $GITEA_TOKEN\". Line: {line}"
                ));
            }
            if line.contains("${{") {
                return Err(format!(
                    "native-ci.yml lane `{command}` must not embed a ${{ ... }} \
                     expression (no secrets interpolation in runner shell text). \
                     Line: {line}"
                ));
            }
            if line.contains("credentials.toml") {
                return Err(format!(
                    "native-ci.yml lane `{command}` must not write or reference \
                     credentials.toml. Line: {line}"
                ));
            }
            let prev = previous_shell_line(&lines, idx).ok_or_else(|| {
                format!(
                    "native-ci.yml lane `{command}` has no preceding shell line \
                     to carry the conditional registry alias"
                )
            })?;
            if prev != NATIVE_CI_TOKEN_CONDITIONAL {
                return Err(format!(
                    "native-ci.yml lane `{command}` must be preceded immediately \
                     by the conditional alias line `{NATIVE_CI_TOKEN_CONDITIONAL}` \
                     (#335: an unconditional leading alias expands empty on the \
                     Firecracker-VM runners -- no step env -- and the registry \
                     answers 401; the conditional lets VM runners fall back to \
                     the baked CARGO_HOME credential). Line: {line}"
                ));
            }
        }
        if matched == 0 {
            return Err(format!(
                "native-ci.yml no longer runs `{command}`; if the lane was \
                 removed on purpose, update this guard's command list"
            ));
        }
    }

    // The token alias must stay narrowly scoped: EVERY non-comment
    // occurrence of the variable must be the exact conditional alias line,
    // and every conditional alias line must be immediately followed by a
    // guarded command (an alias above an unrelated lane is a regression).
    for (idx, line) in lines.iter().enumerate() {
        if !line.contains("CARGO_REGISTRIES_TERRAPHIM_TOKEN") {
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        if trimmed.trim() != NATIVE_CI_TOKEN_CONDITIONAL {
            return Err(format!(
                "CARGO_REGISTRIES_TERRAPHIM_TOKEN appears on a non-comment \
                 native-ci.yml line that is not exactly the conditional alias \
                 `{NATIVE_CI_TOKEN_CONDITIONAL}` (line {}): the old \
                 single-line leading-assignment forms are regressions -- the \
                 unconditional Bearer form expands empty on VM runners and the \
                 raw form lacks the authentication scheme (#335, PR #332): {line}",
                idx + 1
            ));
        }
        let next = lines[idx + 1..]
            .iter()
            .map(|l| l.trim())
            .find(|l| !l.is_empty() && !l.starts_with('#'));
        match next {
            Some(n)
                if NATIVE_CI_TOKEN_GUARDED_COMMANDS
                    .iter()
                    .any(|c| n.contains(c)) => {}
            _ => {
                return Err(format!(
                    "native-ci.yml line {} carries the conditional registry \
                     alias but is not immediately followed by a guarded lane \
                     command; the alias must stay scoped to the lanes that \
                     resolve the private registry: {line}",
                    idx + 1
                ));
            }
        }
    }
    Ok(())
}

/// The workspace test, coverage and checklist lanes carry the conditional
/// alias for the private `terraphim` registry.
#[test]
fn native_ci_aliases_gitea_token_for_the_registry_resolving_lanes() {
    let root = workspace_root();
    let workflow = root.join(".gitea/workflows/native-ci.yml");
    assert!(workflow.is_file(), "missing {}", workflow.display());
    let text = std::fs::read_to_string(&workflow).expect("read native-ci.yml");
    if let Err(diagnostic) = validate_native_ci_token_aliases(&text) {
        panic!("{diagnostic}");
    }
}

/// Mutation coverage for the scope sweep: an alias anywhere except the
/// conditional line directly above a guarded lane must be rejected, while
/// documentation comments mentioning the variable stay legitimate.
#[test]
fn native_ci_token_alias_rejected_off_guarded_run_lanes() {
    let root = workspace_root();
    let text = std::fs::read_to_string(root.join(".gitea/workflows/native-ci.yml"))
        .expect("read native-ci.yml");

    // Mutate from a text in which every guarded lane already carries the
    // conditional alias, so substitutions below are meaningful regardless of
    // the workflow's current state (the main guard above validates the
    // as-shipped workflow).
    let conditional_text = {
        let mut t = text.to_string();
        for command in NATIVE_CI_TOKEN_GUARDED_COMMANDS {
            if t.lines().any(|l| {
                l.trim() == NATIVE_CI_TOKEN_CONDITIONAL
                    || (l.contains(command) && l.contains(NATIVE_CI_TOKEN_ALIAS))
            }) {
                continue;
            }
            // Lane currently lacks the alias: inject the conditional line
            // directly above the lane so this mutation harness always has
            // something to replace/remove. The main guard rejects the
            // unshipped form.
            if let Some(at) = t.find(command) {
                let line_start = t[..at].rfind('\n').map(|p| p + 1).unwrap_or(0);
                t.insert_str(
                    line_start,
                    &format!("          {NATIVE_CI_TOKEN_CONDITIONAL}\n"),
                );
            }
        }
        t
    };

    // Unrelated run lane carrying the conditional alias must be rejected.
    let unrelated = format!(
        "{conditional_text}\n          {NATIVE_CI_TOKEN_CONDITIONAL}\n      - run: cargo test -p terraphim_sessions --all-features\n"
    );
    assert!(
        validate_native_ci_token_aliases(&unrelated).is_err(),
        "conditional alias above an unrelated run lane must be rejected"
    );

    // The old unconditional leading-assignment form must be rejected: it
    // expands empty on the VM runners (#335).
    let unconditional = conditional_text.replace(
        &format!("          {NATIVE_CI_TOKEN_CONDITIONAL}\n"),
        &format!("      - run: {NATIVE_CI_TOKEN_ALIAS} cargo test -p terraphim_agent --test packaged_install_graph_regression -- --nocapture\n"),
    );
    assert_ne!(
        unconditional, conditional_text,
        "mutation must change the workflow text"
    );
    assert!(
        validate_native_ci_token_aliases(&unconditional).is_err(),
        "unconditional single-line alias must be rejected (empty expansion on VM runners)"
    );

    // Raw token without the Bearer scheme must be rejected: the registry
    // answers `note: the token does not include an authentication scheme`
    // and HTTP 401 (PR #332 run 33980 / job 68643).
    let raw = conditional_text.replace(
        "export CARGO_REGISTRIES_TERRAPHIM_TOKEN=\"Bearer $GITEA_TOKEN\"",
        "export CARGO_REGISTRIES_TERRAPHIM_TOKEN=\"$GITEA_TOKEN\"",
    );
    assert_ne!(
        raw, conditional_text,
        "mutation must change the workflow text"
    );
    assert!(
        validate_native_ci_token_aliases(&raw).is_err(),
        "raw-token alias without the Bearer scheme must be rejected"
    );

    // A wrong scheme must be rejected too.
    let wrong_scheme = conditional_text.replace(
        "export CARGO_REGISTRIES_TERRAPHIM_TOKEN=\"Bearer $GITEA_TOKEN\"",
        "export CARGO_REGISTRIES_TERRAPHIM_TOKEN=\"Token $GITEA_TOKEN\"",
    );
    assert_ne!(
        wrong_scheme, conditional_text,
        "mutation must change the workflow text"
    );
    assert!(
        validate_native_ci_token_aliases(&wrong_scheme).is_err(),
        "alias with a non-Bearer scheme must be rejected"
    );

    // Dropping the conditional line from any guarded lane must be rejected.
    for command in NATIVE_CI_TOKEN_GUARDED_COMMANDS {
        let cl: Vec<&str> = conditional_text.lines().collect();
        let mut out: Vec<&str> = Vec::new();
        for (i, line) in cl.iter().enumerate() {
            if line.contains(command) && !line.trim_start().starts_with('#') {
                if i > 0 && cl[i - 1].trim() == NATIVE_CI_TOKEN_CONDITIONAL {
                    out.pop();
                }
                out.push(line);
            } else {
                out.push(line);
            }
        }
        let dropped = out.join("\n");
        assert_ne!(
            dropped, conditional_text,
            "mutation must change the workflow text"
        );
        assert!(
            validate_native_ci_token_aliases(&dropped).is_err(),
            "guarded lane `{command}` without the conditional alias must be rejected"
        );
    }

    // Documentation comments mentioning the variable remain legitimate.
    let commented = format!(
        "{conditional_text}\n      # CARGO_REGISTRIES_TERRAPHIM_TOKEN aliases the runner-inherited GITEA_TOKEN.\n"
    );
    assert!(
        validate_native_ci_token_aliases(&commented).is_ok(),
        "documentation comments mentioning the variable must stay legitimate"
    );
}

/// The publish provenance gate must keep working.
///
/// It is what stops another unreproducible release: four of the last four
/// artefacts before #112 were published from dirty trees or commits unreachable
/// from `main`. Its own tests build throwaway repos per failure mode.
#[test]
fn publish_gate_tests_pass() {
    let root = workspace_root();
    let script = root.join("scripts/tests/publish-gate-test.sh");
    assert!(script.is_file(), "missing {}", script.display());

    let out = Command::new("bash")
        .arg(&script)
        .current_dir(&root)
        .output()
        .expect("run publish-gate tests");

    assert!(
        out.status.success(),
        "publish-gate tests failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

/// Collect every `.rs` file under `crates/`, skipping build directories.
///
/// Uses `std::fs` rather than shelling out to `fd`/`rg`: the Gitea runner's
/// program allowlist rejects anything that is not `cargo` or a repo script, and
/// a guard that silently cannot run is worse than no guard.
fn workspace_rust_sources() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                // Build output and vendored sources are not this repo's code.
                if name.starts_with("target") || name == ".git" {
                    continue;
                }
                walk(&path, out);
            } else if file_type.is_file() && path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    let mut out = Vec::new();
    walk(&workspace_root().join("crates"), &mut out);
    // This guard file quotes the very literals it forbids, so exclude it.
    //
    // The exclusion is by **path**, not by file name: excluding by name would
    // silently drop every other file called `ci_guards.rs` in the tree, and a
    // new environment-mutation site could hide behind such a name
    // (terraphim-clients#513).
    let own_path = own_guard_path();
    let own_name = Path::new(file!())
        .file_name()
        .expect("guard file name")
        .to_owned();
    out.retain(|path| {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        match own_path.as_deref() {
            Some(own) => canonical != own,
            // The guard file could not be located, so fall back to the old
            // name-based exclusion rather than scanning the guard itself.
            None => path.file_name() != Some(own_name.as_os_str()),
        }
    });
    out.sort();
    out
}

/// The absolute path of this guard file.
///
/// `file!()` is relative to the package root in some cargo invocations and to
/// the workspace root in others, so the file name is combined with the
/// package's `tests` directory rather than trusting it.
fn own_guard_path() -> Option<PathBuf> {
    let name = Path::new(file!()).file_name()?;
    std::fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(name),
    )
    .ok()
}

/// Every `FilePicker::new` call must refuse fff-search's mmap content cache.
///
/// fff-search's only `memmap2::Mmap::map` call sits in `get_cached_content`, and
/// its safety contract requires that the mapped file is not modified
/// concurrently. The crate delegates that guarantee to a background watcher
/// which `FilePicker::new` never installs, so a concurrent writer produces
/// invalid-UTF-8 match text and an in-place truncation raises SIGBUS (EXP-302
/// killed `terraphim_mcp_server --sse` with exit 135 this way). The remedy is a
/// budget whose `max_files` is 0, which makes `get_cached_content` bail at its
/// count guard before it maps anything.
///
/// Leaving `cache_budget` at `None` -- or omitting it, which `Default` turns
/// into `None` -- asks fff-search to size a budget from the repo and reopens the
/// finding. Hence: no `cache_budget: None` anywhere, and every picker must name
/// `no_mmap_budget()` and `follow_symlinks: false` in its options block.
///
/// See UF-039 / #293.
#[test]
fn every_file_picker_refuses_the_mmap_cache() {
    // Built by concatenation so this test's own source does not contain the
    // literal it forbids (the walk excludes this file too, belt and braces).
    let forbidden = concat!("cache_budget: ", "None");

    for path in workspace_rust_sources() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let display = path.display();

        for (i, line) in text.lines().enumerate() {
            assert!(
                !line.contains(forbidden),
                "{display}:{} relies on fff-search sizing its own mmap cache budget; \
                 pass `Some(no_mmap_budget())` instead (UF-039 / #293)",
                i + 1,
            );
        }

        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if !line.contains("FilePicker::new(") {
                continue;
            }
            // The options block runs from the call to the struct-update tail.
            let end = lines[i..]
                .iter()
                .position(|l| l.contains("..FilePickerOptions::default()"))
                .map(|off| i + off)
                .unwrap_or_else(|| {
                    panic!(
                        "{display}:{} opens a FilePicker without a \
                         `..FilePickerOptions::default()` tail; this guard cannot \
                         establish what its options are",
                        i + 1
                    )
                });
            let block = lines[i..=end].join("\n");

            assert!(
                block.contains("no_mmap_budget()"),
                "{display}:{} opens a FilePicker without `no_mmap_budget()`; \
                 fff-search would then mmap file content with no invalidation \
                 (UF-039 / #293)",
                i + 1,
            );
            // fff-search stores relative paths lossily and then truncates them
            // into a fixed 4096-byte buffer behind `from_utf8_unchecked`, so a
            // non-UTF-8 or over-long entry name yields an invalid `&str` and can
            // panic in `DirItem::dir_name`. The base path is attacker-chosen, so
            // the tree must be refused before the picker sees it. UF-040 / #296.
            let preceding = lines[i.saturating_sub(40)..i].join("\n");
            assert!(
                preceding.contains("reject_hostile_tree("),
                "{display}:{} opens a FilePicker without a `reject_hostile_tree(` \
                 call in the preceding 40 lines; a hostile entry name would then \
                 reach fff-search's `from_utf8_unchecked` (UF-040 / #296)",
                i + 1,
            );

            assert!(
                block.contains("follow_symlinks: false"),
                "{display}:{} opens a FilePicker without an explicit \
                 `follow_symlinks: false`; the guard reasoning assumes symlinks \
                 are not followed and must not rest on an upstream default \
                 (Refs #293)",
                i + 1,
            );
        }
    }
}

/// Every crate that depends on fff-search must pin it exactly, at 0.11.0.
///
/// fff-search 0.10.6 added a fresh, unbudgeted `memmap2::Mmap::map` in
/// `get_content_for_search` for files at or above `FRESH_MMAP_THRESHOLD`
/// (256 KiB on Linux), which a concurrent truncation turns into SIGBUS (UF-039,
/// dmtrKovalenko/fff#926). The release train moved every crate to 0.11.0 with a
/// file-size bound one byte under that threshold (owner decision, fff-search
/// option 1, terraphim-ai#3720); the bound copies 0.11.0's Linux value, so a
/// minor bump must be deliberate and recheck it. Refs #293, #257.
#[test]
fn fff_search_is_pinned_exactly() {
    let root = workspace_root();
    for crate_name in ["terraphim_grep", "terraphim_mcp_server", "terraphim_tools"] {
        let manifest = root.join("crates").join(crate_name).join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .unwrap_or_else(|e| panic!("read {}: {e}", manifest.display()));

        let decl = text
            .lines()
            .find(|l| l.trim_start().starts_with("fff-search = "))
            .unwrap_or_else(|| panic!("{} declares no fff-search dependency", manifest.display()));

        assert!(
            decl.contains(r#"version = "=0.11.0""#),
            "{} must pin fff-search exactly (`version = \"=0.11.0\"`); a caret \
             requirement lets a minor bump reintroduce UF-039 (Refs #293, #257). \
             Found: {decl}",
            manifest.display(),
        );
    }
}

/// Native jobs must not inherit a host compiler-cache wrapper. Target and build
/// directories are managed per checkout by the runner's mbx Cargo shim.
#[test]
fn native_ci_disables_shared_compiler_wrappers() {
    let text = std::fs::read_to_string(workspace_root().join(".gitea/workflows/native-ci.yml"))
        .expect("read native workflow");
    let lines: Vec<_> = text.lines().collect();
    let mut commands = 0;
    for (index, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        if line.starts_with('#') || line.starts_with("- name:") || !line.contains("cargo ") {
            continue;
        }
        commands += 1;
        let scoped = line.contains("RUSTC_WRAPPER=\"\" RUSTC_WORKSPACE_WRAPPER=\"\"");
        let exported = previous_shell_line(&lines, index).is_some_and(|previous| {
            previous.starts_with("export RUSTC_WRAPPER=\"\" RUSTC_WORKSPACE_WRAPPER=\"\"")
        });
        assert!(
            scoped || exported,
            "native Cargo command inherits a shared wrapper: {line}"
        );
    }
    assert!(
        commands >= 15,
        "native workflow unexpectedly lost Cargo checks"
    );
}

/// Gitea matches all listed labels. The native client lane executes the ELF
/// returned by Cargo, so its runner must support the build worker's ABI.
#[test]
fn native_client_jobs_require_a_compatible_execution_host() {
    let yaml = std::fs::read_to_string(workspace_root().join(".gitea/workflows/native-ci.yml"))
        .expect("read native workflow");
    let workflow: terraphim_yaml::Value =
        terraphim_yaml::from_str(&yaml).expect("parse native workflow");
    let labels = workflow["jobs"]["build"]["runs-on"]
        .as_sequence()
        .expect("native runtime capability labels");
    for required in ["terraphim-native", "ubuntu-latest"] {
        assert!(labels.iter().any(|label| label.as_str() == Some(required)));
    }
}

/// The native runner passes step-level environment to its remote compiler.
#[test]
fn native_workspace_build_has_a_cold_compilation_budget() {
    let workflow = std::fs::read_to_string(workspace_root().join(".gitea/workflows/native-ci.yml"))
        .expect("read native workflow");
    let workflow: terraphim_yaml::Value =
        terraphim_yaml::from_str(&workflow).expect("parse native workflow");
    let steps = workflow["jobs"]["build"]["steps"]
        .as_sequence()
        .expect("native build steps");
    let build = steps
        .iter()
        .find(|step| {
            step["run"]
                .as_str()
                .is_some_and(|command| command.ends_with("cargo build --workspace"))
        })
        .expect("workspace build step");
    assert_eq!(build["env"]["RCH_BUILD_TIMEOUT_SEC"].as_str(), Some("900"));
}

/// The native lane must run the scoped server cleanup, and must do so in a way the
/// runner can actually execute.
///
/// This guard used to require `if: always()` verbatim. The runner does not implement
/// step `if:` expressions and refuses to compile the whole workflow when it meets one
/// ("unsupported step `if` expression `always()`; refusing to execute it
/// unconditionally", run 45533), so the guard was asserting a configuration that could
/// not build - and the lane was dead for every push, which is worse than the gap it
/// was guarding. It also acquires a second job: the runner aborts on the first failing
/// step, so `always()` could not have delivered cleanup after a failure anyway.
///
/// The achievable guarantee, encoded here: the cleanup runs both before the test lane
/// (so a previous run that died holding a server cannot poison this one) and after it,
/// and no step carries a conditional the runner would reject.
#[test]
fn native_ci_cleanup_runs_without_unsupported_step_conditions() {
    let root = workspace_root();
    let workflow = std::fs::read_to_string(root.join(".gitea/workflows/native-ci.yml"))
        .expect("read native workflow");

    assert!(
        !workflow.contains("\n        if:"),
        "step `if:` expressions are unsupported by the native runner and fail workflow \
         compilation for the whole job; express the condition inside the script instead"
    );

    let invocations = workflow
        .matches("bash ./scripts/ci/cleanup_terraphim_servers.sh")
        .count();
    assert!(
        invocations >= 2,
        "native CI must clear checkout-scoped servers both before and after the test \
         lane (found {invocations} invocation(s)); the runner aborts on first failure, so \
         a trailing cleanup alone never runs for the case that leaves a server behind"
    );
}

#[cfg(target_os = "linux")]
struct TestProcess(Child);

#[cfg(target_os = "linux")]
impl TestProcess {
    fn spawn(binary: &Path, cwd: &Path, script: &str) -> Self {
        Self(
            Command::new(binary)
                .args(["-c", script])
                .current_dir(cwd)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("spawn controlled cleanup process"),
        )
    }

    fn id(&self) -> u32 {
        self.0.id()
    }

    fn is_running(&mut self) -> bool {
        self.0
            .try_wait()
            .expect("inspect controlled process")
            .is_none()
    }

    fn wait_for_exit(&mut self, context: &str) -> std::process::ExitStatus {
        let mut exit = ExitWatch::new(self.id());
        if exit.wait(Duration::from_secs(5)).is_none() {
            // Kill first, so that the watcher can finish.
            let _ = self.0.kill();
            exit.join();
            panic!(
                "{context} process {} did not exit within 5 seconds",
                self.id()
            );
        }
        exit.join();
        self.0.wait().expect("reap controlled process")
    }
}

#[cfg(target_os = "linux")]
impl Drop for TestProcess {
    fn drop(&mut self) {
        if self.is_running() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// Lines of a child's stdout, delivered as they arrive.
#[cfg(target_os = "linux")]
fn lines_from(stdout: std::process::ChildStdout) -> std::sync::mpsc::Receiver<String> {
    let (send, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

#[cfg(target_os = "linux")]
fn expect_line(lines: &std::sync::mpsc::Receiver<String>, expected: &str) {
    let line = lines
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|error| panic!("waiting for `{expected}`: {error}"));
    assert_eq!(line, expected);
}

#[cfg(target_os = "linux")]
fn copy_test_server(source: &Path, destination: &Path) {
    // Copy in a separate process so the multithreaded test runner cannot
    // inherit the destination's writable descriptor while forking another
    // child. Waiting for cp and syncing the closed copy prevents ETXTBSY when
    // the test starts the copied executable below.
    let status = Command::new("cp")
        .arg(source)
        .arg(destination)
        .status()
        .expect("copy stand-in executable for cleanup test");
    assert!(
        status.success(),
        "copying stand-in executable failed: {status}"
    );
    std::fs::File::open(destination)
        .expect("open copied executable for sync")
        .sync_all()
        .expect("sync copied executable");
}

/// A POSIX shell to use as the stand-in `terraphim_server` binary.
///
/// The cleanup test needs an executable that accepts `-c <script>`, stays
/// alive and handles TERM. `dash` is not installed everywhere (on Arch
/// `/bin/sh` is bash), so the candidates are tried in order and the test
/// skips when none of them exists. Refs #498.
#[cfg(target_os = "linux")]
fn stand_in_shell() -> Option<&'static Path> {
    ["/usr/bin/dash", "/bin/dash", "/usr/bin/sh", "/bin/sh"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())
}

/// Linux regression coverage for checkout-scoped process identity checks.
#[test]
#[cfg(target_os = "linux")]
fn cleanup_script_only_signals_verified_checkout_processes() {
    let root = workspace_root();

    let temp = tempfile::tempdir().expect("create cleanup test directory");
    let checkout = temp.path().join("checkout");
    let nested = checkout.join("nested");
    let other = temp.path().join("other");
    std::fs::create_dir_all(&nested).expect("create nested checkout directory");
    std::fs::create_dir(&other).expect("create other checkout directory");

    let Some(shell) = stand_in_shell() else {
        eprintln!("skipping: no POSIX shell available to stand in for terraphim_server");
        return;
    };

    let server_binary = checkout.join("terraphim_server");
    copy_test_server(shell, &server_binary);
    let mut matching = TestProcess::spawn(&server_binary, &nested, "trap 'exit 0' TERM; read -r _");
    let mut other_checkout =
        TestProcess::spawn(&server_binary, &other, "trap 'exit 0' TERM; read -r _");
    let marker = temp.path().join("replaced-marker");
    std::fs::write(&marker, "replaced\n").expect("write replacement marker");
    let mut replaced = TestProcess::spawn(
        &server_binary,
        &checkout,
        &format!(
            "trap 'exec /bin/cat \"{}\" -' USR1; echo armed; read -r _",
            marker.display()
        ),
    );
    let replaced_lines = lines_from(replaced.0.stdout.take().expect("piped stdout"));
    expect_line(&replaced_lines, "armed");
    let replaced_pid = replaced.id();

    let barrier = temp.path().join("barrier");
    // The script writes to `.scanned`; as a FIFO, that write is the event.
    let scanned = barrier.with_extension("scanned");
    let made = Command::new("mkfifo")
        .arg(&scanned)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo failed: {made}");
    let mut cleanup = TestProcess(
        Command::new("bash")
            .arg(root.join("scripts/ci/cleanup_terraphim_servers.sh"))
            .current_dir(&checkout)
            .env("TERRAPHIM_CLEANUP_TEST_BARRIER", &barrier)
            .spawn()
            .expect("run cleanup script"),
    );

    let (reached, barrier_reached) = std::sync::mpsc::channel();
    let fifo = scanned.clone();
    std::thread::spawn(move || {
        let _ = reached.send(std::fs::read(fifo));
    });
    barrier_reached
        .recv_timeout(Duration::from_secs(5))
        .expect("cleanup did not reach scan barrier")
        .expect("read scan barrier");

    // Keep the same PID while replacing its executable. The scan snapshot must
    // therefore reject it before signalling, independently of PID allocation.
    let signal_status = Command::new("kill")
        .args(["-USR1", &replaced_pid.to_string()])
        .status()
        .expect("request in-place process replacement");
    assert!(signal_status.success(), "failed to request replacement");
    expect_line(&replaced_lines, "replaced");
    let replacement_exe = std::fs::read_link(format!("/proc/{replaced_pid}/exe"))
        .expect("replacement process remains alive");
    // Compare the resolved targets: `/bin/cat` is a symlink to
    // `/usr/bin/sleep` on some distributions and a real file on others, and
    // `/proc/<pid>/exe` always names the resolved file. Refs #498.
    assert_eq!(
        std::fs::canonicalize(&replacement_exe).unwrap_or(replacement_exe.clone()),
        std::fs::canonicalize("/bin/cat").unwrap_or_else(|_| Path::new("/bin/cat").to_path_buf()),
        "controlled process did not replace its executable"
    );
    std::fs::write(barrier.with_extension("continue"), b"").expect("release cleanup barrier");

    let status = cleanup.wait_for_exit("cleanup script");
    assert!(status.success(), "cleanup script failed with {status}");
    matching.wait_for_exit("matching checkout");
    assert!(
        other_checkout.is_running(),
        "process in another cwd was signalled"
    );
    assert!(
        replaced.is_running(),
        "in-place replacement process was signalled"
    );
}

/// The test-only scan barrier must never leave a cleanup process waiting
/// indefinitely when its controlling test fails before releasing it.
#[test]
#[cfg(target_os = "linux")]
fn cleanup_script_test_barrier_has_a_deadline() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create cleanup deadline directory");
    let barrier = temp.path().join("unreleased-barrier");
    let mut cleanup = TestProcess(
        Command::new("bash")
            .arg(root.join("scripts/ci/cleanup_terraphim_servers.sh"))
            .current_dir(temp.path())
            .env("TERRAPHIM_CLEANUP_TEST_BARRIER", &barrier)
            .env("TERRAPHIM_CLEANUP_TEST_BARRIER_TIMEOUT_SECONDS", "1")
            .spawn()
            .expect("run cleanup script with unreleased barrier"),
    );

    let status = cleanup.wait_for_exit("cleanup script barrier deadline");
    assert_eq!(
        status.code(),
        Some(1),
        "unreleased cleanup barrier must fail with a diagnostic"
    );
}

/// A known environment-mutation site: the workspace-relative file, the
/// call-shaped needle, and how many times it appears there.
struct EnvMutationSite {
    file: &'static str,
    needle: &'static str,
    count: usize,
}

/// Call-shaped needles that indicate an environment mutation.
///
/// The shapes are call-shaped rather than word-shaped so a prose mention in a
/// comment does not match. `set_env_var(` also covers the qualified
/// `terraphim_test_utils::set_env_var(` spelling.
const ENV_MUTATION_NEEDLES: &[&str] = &[
    "env::set_var(",
    "env::remove_var(",
    "set_env_var(",
    "remove_env_var(",
    "EnvVarGuard",
];

/// Every environment-mutation site that is still allowed to exist.
///
/// Seeded with the inventory measured on `main` (see
/// `docs/plans/research-env-mutation-guard-2026-11-12.md`). The list shrinks
/// as the remediation lands: a commit that removes a site must decrement the
/// count in the same change, and delete the entry when it reaches zero. A
/// stale entry fails this guard, so the list cannot rot.
const KNOWN_ENV_MUTATION_SITES: &[EnvMutationSite] = &[
    EnvMutationSite {
        file: "crates/terraphim_update/tests/managed_mode_home_env.rs",
        needle: "env::set_var(",
        count: 2,
    },
    EnvMutationSite {
        file: "crates/terraphim_update/tests/managed_mode_home_env.rs",
        needle: "env::remove_var(",
        count: 1,
    },
];

/// Count the environment-mutation sites in `file`, one entry per needle that
/// occurs in it.
fn collect_env_mutation_sites(file: &Path, root: &Path) -> Vec<(String, &'static str, usize)> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let relative = file
        .strip_prefix(root)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/");

    ENV_MUTATION_NEEDLES
        .iter()
        .filter_map(|needle| {
            let count = text.matches(needle).count();
            (count > 0).then(|| (relative.clone(), *needle, count))
        })
        .collect()
}

/// No new environment mutation may be introduced under `crates/`.
///
/// Two shapes are guarded, because only one of them is visible to
/// `forbid(unsafe_code)` (#310):
///
/// 1. the direct `std::env::set_var` / `std::env::remove_var` calls, each of
///    which needs an `unsafe` block today, and
/// 2. the *safe* wrapper `terraphim_test_utils::set_env_var` /
///    `remove_env_var` / `EnvVarGuard`, which is safe API over `unsafe
///    set_var` and therefore invisible to a `forbid(unsafe_code)` gate.
///
/// The shape spread twice in four weeks (6 -> 14 unsafe blocks under
/// `crates/`) because both landings carried a plausible SAFETY comment, so
/// human review demonstrably does not catch it. This arm is the interim stop
/// while the remediation train runs; the allow-list shrinks with it.
///
/// Refs #375, #310, #373, #374.
#[test]
fn no_new_environment_mutation_sites() {
    let root = workspace_root();
    let files = workspace_rust_sources();

    let mut found: Vec<(String, &'static str, usize)> = Vec::new();
    for file in &files {
        found.extend(collect_env_mutation_sites(file, &root));
    }

    let mut new_sites: Vec<String> = Vec::new();
    for (file, needle, count) in &found {
        let allowed = KNOWN_ENV_MUTATION_SITES
            .iter()
            .find(|site| site.file == file.as_str() && site.needle == *needle)
            .map(|site| site.count)
            .unwrap_or(0);
        if *count > allowed {
            new_sites.push(format!(
                "  {file}: {count} x '{needle}' (allow-list says {allowed})"
            ));
        }
    }

    let mut stale_entries: Vec<String> = Vec::new();
    for site in KNOWN_ENV_MUTATION_SITES {
        let actual = found
            .iter()
            .find(|(file, needle, _)| file == site.file && *needle == site.needle)
            .map(|(_, _, count)| *count)
            .unwrap_or(0);
        if actual != site.count {
            stale_entries.push(format!(
                "  {}: allow-list says {} x '{}', the tree has {actual}",
                site.file, site.count, site.needle
            ));
        }
    }

    assert!(
        new_sites.is_empty(),
        "new environment-mutation sites under crates/:\n{}\n\n\
         Mutating the process environment is `unsafe` (it is not thread safe) and \
         the tests that do it raced with readers in the same binary -- see \
         terraphim-clients#373 and #374. Inject the value instead: pass the home \
         root or the setting as a parameter (see #374 for the `check_for_updates_\
         auto_with_policy_in` seam), or scope the change to the spawned child \
         with `Command::env`. `forbid(unsafe_code)` (#310) is the permanent \
         gate; this arm is the interim stop.",
        new_sites.join("\n")
    );

    assert!(
        stale_entries.is_empty(),
        "the allow-list no longer matches the tree:\n{}\n\n\
         Each remediation commit must remove its own entry in the same change \
         (decrement the count, delete the entry when it reaches zero). A stale \
         entry means the list is decaying into a rubber stamp.",
        stale_entries.join("\n")
    );

    // Re-entry path: the wrapper lives in another crate, so this repository
    // can only guard its call sites. Once they are gone, no member may depend
    // on `terraphim_test_utils` any more -- otherwise one dev-dependency line
    // re-opens the whole pattern. Until then the arm reports the state
    // instead of failing, so the remediation train is not blocked.
    let wrapper_sites_remaining = KNOWN_ENV_MUTATION_SITES
        .iter()
        .any(|site| site.needle == "set_env_var(" || site.needle == "remove_env_var(");
    let members_using_test_utils = member_manifests_depending_on("terraphim_test_utils");

    if wrapper_sites_remaining {
        assert!(
            !members_using_test_utils.is_empty(),
            "the allow-list still has wrapper sites but no member depends on \
             terraphim_test_utils any more; the manifest rule is now active, \
             so this state is inconsistent"
        );
        return;
    }

    assert!(
        members_using_test_utils.is_empty(),
        "no member may depend on terraphim_test_utils now that the last \
         wrapper site is gone (it re-opens the unsafe env-mutation pattern):\n{}",
        members_using_test_utils.join("\n")
    );
}

/// Whether a dependency table lists `dependency`.
///
/// A dependency can be listed under another name (`tutils = { package =
/// "terraphim_test_utils", ... }`), so the `package` key is checked as well:
/// the rename is a legal way to re-add the dependency, and the manifest rule
/// must see it (terraphim-clients#513).
fn table_mentions_dependency(table: &toml::Table, dependency: &str) -> bool {
    table.iter().any(|(key, value)| {
        key == dependency
            || value
                .as_table()
                .and_then(|spec| spec.get("package"))
                .and_then(|package| package.as_str())
                == Some(dependency)
    })
}

/// Every dependency table of a manifest, including the target-specific ones.
///
/// `[target.'cfg(unix)'.dev-dependencies]` is a legal place to re-add a
/// dependency, so the target tables are scanned as well
/// (terraphim-clients#513).
fn dependency_tables(parsed: &toml::Table) -> Vec<&toml::Table> {
    const SECTIONS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

    let mut tables = Vec::new();
    for section in SECTIONS {
        if let Some(table) = parsed.get(section).and_then(|value| value.as_table()) {
            tables.push(table);
        }
    }
    if let Some(targets) = parsed.get("target").and_then(|value| value.as_table()) {
        for (_, target) in targets.iter() {
            let Some(target) = target.as_table() else {
                continue;
            };
            for section in SECTIONS {
                if let Some(table) = target.get(section).and_then(|value| value.as_table()) {
                    tables.push(table);
                }
            }
        }
    }
    tables
}

/// Whether a manifest mentions `dependency` anywhere it can be declared.
///
/// The workspace manifest's `[workspace.dependencies]` counts too: a member
/// can inherit the dependency from there (terraphim-clients#513).
fn manifest_mentions_dependency(text: &str, dependency: &str) -> bool {
    let Ok(parsed) = text.parse::<toml::Table>() else {
        return false;
    };
    if dependency_tables(&parsed)
        .iter()
        .any(|table| table_mentions_dependency(table, dependency))
    {
        return true;
    }
    parsed
        .get("workspace")
        .and_then(|workspace| workspace.as_table())
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(|dependencies| dependencies.as_table())
        .is_some_and(|table| table_mentions_dependency(table, dependency))
}

/// Member manifests that list `dependency` (dev-dependencies included).
fn member_manifests_depending_on(dependency: &str) -> Vec<String> {
    let root = workspace_root();
    let mut out = Vec::new();

    // The workspace manifest can carry the dependency for its members.
    let workspace_manifest = root.join("Cargo.toml");
    if let Ok(text) = std::fs::read_to_string(&workspace_manifest)
        && manifest_mentions_dependency(&text, dependency)
    {
        out.push(workspace_manifest.to_string_lossy().replace('\\', "/"));
    }

    let Ok(members) = std::fs::read_dir(root.join("crates")) else {
        out.sort();
        return out;
    };
    for member in members.flatten() {
        let manifest = member.path().join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        if manifest_mentions_dependency(&text, dependency) {
            out.push(manifest.to_string_lossy().replace('\\', "/"));
        }
    }
    out.sort();
    out
}

/// The manifest rule must see every legal way to re-add a dependency
/// (terraphim-clients#513).
///
/// The dependency can be renamed (`tutils = { package = "..." }`), declared
/// for a target only (`[target.'cfg(unix)'.dev-dependencies]`), or inherited
/// from the workspace manifest. Each of those is a way to re-open the pattern
/// the manifest rule exists to stop.
#[test]
fn the_manifest_rule_sees_every_way_to_re_add_a_dependency() {
    let plain = r#"
[dev-dependencies]
terraphim_test_utils = { version = "1.20.3", registry = "terraphim" }
"#;
    assert!(
        manifest_mentions_dependency(plain, "terraphim_test_utils"),
        "a plain dev-dependency must be detected"
    );

    let renamed = r#"
[dev-dependencies]
tutils = { package = "terraphim_test_utils", version = "1.20.3", registry = "terraphim" }
"#;
    assert!(
        manifest_mentions_dependency(renamed, "terraphim_test_utils"),
        "a renamed dependency must be detected"
    );

    let target_specific = r#"
[target.'cfg(unix)'.dev-dependencies]
terraphim_test_utils = { version = "1.20.3", registry = "terraphim" }
"#;
    assert!(
        manifest_mentions_dependency(target_specific, "terraphim_test_utils"),
        "a target-specific dependency must be detected"
    );

    let from_the_workspace = r#"
[workspace.dependencies]
terraphim_test_utils = { version = "1.20.3", registry = "terraphim" }
"#;
    assert!(
        manifest_mentions_dependency(from_the_workspace, "terraphim_test_utils"),
        "a workspace-level dependency must be detected"
    );

    let unrelated = r#"
[dev-dependencies]
serde = "1"
"#;
    assert!(
        !manifest_mentions_dependency(unrelated, "terraphim_test_utils"),
        "an unrelated manifest must not be reported"
    );
}

/// The publish workflow must stay inside the runner's command policy.
///
/// The terraphim-native runner inspects the literal first token of every
/// `run:` line and rejects anything that is not on its allowlist; a multi-line
/// block - with comments, shell conditionals or heredocs - is rejected before
/// the first step runs, which is why the publish workflow could never publish
/// anything (terraphim-clients#400). The policy classifies the workflow's
/// text, not a script's contents, so the workflow calls a checked-in script
/// with a single line - the shape the native-ci lanes use.
const RUNNER_ALLOWED_PROGRAMS: [&str; 3] = ["bash", "cargo", "test"];

/// Validate the publish workflow's commands against the runner's policy.
///
/// Returns `Err` with a diagnostic on the first violation.
fn validate_publish_workflow_commands(text: &str) -> Result<(), String> {
    let Ok(workflow) = terraphim_yaml::from_str::<terraphim_yaml::Value>(text) else {
        return Err("the publish workflow is not valid YAML".to_string());
    };
    let Some(steps) = workflow
        .get("jobs")
        .and_then(|jobs| jobs.get("publish"))
        .and_then(|job| job.get("steps"))
        .and_then(|steps| steps.as_sequence())
    else {
        return Err("the publish workflow has no jobs.publish.steps".to_string());
    };

    for step in steps {
        let name = step
            .get("name")
            .and_then(|name| name.as_str())
            .unwrap_or("<unnamed>");
        let Some(run) = step.get("run").and_then(|run| run.as_str()) else {
            continue;
        };

        if run.contains('\n') {
            return Err(format!(
                "publish-registry.yml step '{name}' has a multi-line run: the runner's \
                 policy classifies the first token of the line and rejects the block \
                 before any step runs (terraphim-clients#400). Move the shell into a \
                 checked-in script and call it with one line."
            ));
        }
        if run.contains("${{") {
            return Err(format!(
                "publish-registry.yml step '{name}' embeds a ${{{{ ... }}}} expression in \
                 its run: an expression is classified as a program. Pass it through the \
                 step's env: instead."
            ));
        }
        let program = run.split_whitespace().next().unwrap_or_default();
        if !RUNNER_ALLOWED_PROGRAMS.contains(&program) {
            return Err(format!(
                "publish-registry.yml step '{name}' runs '{program}', which is not on the \
                 runner's allowlist ({:?}). Allowed: cargo, repo scripts (bash) and \
                 test (terraphim-clients#400).",
                RUNNER_ALLOWED_PROGRAMS
            ));
        }
        if program == "bash" {
            let script = run.split_whitespace().nth(1).unwrap_or_default();
            if script.starts_with('-') || script.is_empty() {
                return Err(format!(
                    "publish-registry.yml step '{name}' calls bash without naming a script"
                ));
            }
            if !workspace_root().join(script).is_file() {
                return Err(format!(
                    "publish-registry.yml step '{name}' calls '{script}', which is not a \
                     checked-in script of this repository"
                ));
            }
        }
    }
    Ok(())
}

/// The publish workflow must be able to run on the native runner.
#[test]
fn publish_workflow_uses_only_policy_compatible_commands() {
    let workflow = workspace_root().join(".gitea/workflows/publish-registry.yml");
    let text = std::fs::read_to_string(&workflow).expect("read publish-registry.yml");

    if let Err(diagnostic) = validate_publish_workflow_commands(&text) {
        panic!("{diagnostic}");
    }
}

/// The publish script must refuse what the workflow refuses.
///
/// The script is the whole publish path now, so its refusals are the workflow's
/// refusals: no credential, no crate, a crate terraphim-ai owns, and a crate
/// that is not in the workspace.
#[test]
fn the_publish_script_refuses_what_the_workflow_refused() {
    use std::process::Command;

    let script = workspace_root().join("scripts/release/publish-registry.sh");
    assert!(script.is_file(), "missing {}", script.display());

    // A scratch CARGO_HOME, so the script's credential write cannot touch the
    // developer's own cargo configuration.
    let scratch = tempfile::tempdir().expect("tempdir");
    let cargo_home = scratch.path().to_string_lossy().to_string();

    let run = |token: Option<&str>, crate_name: Option<&str>| {
        let mut command = Command::new("bash");
        command
            .arg(script.to_str().expect("utf8 path"))
            .env("CARGO_HOME", &cargo_home)
            .env_remove("CARGO_REGISTRIES_TERRAPHIM_TOKEN")
            .env_remove("CRATE")
            .env_remove("PUBLISH_DRY_RUN");
        if let Some(token) = token {
            command.env("CARGO_REGISTRIES_TERRAPHIM_TOKEN", token);
        }
        if let Some(crate_name) = crate_name {
            command.env("CRATE", crate_name);
        }
        let output = command.output().expect("run the publish script");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr).to_string(),
        )
    };

    let (code, stderr) = run(None, Some("terraphim_sessions"));
    assert_eq!(code, 2, "a missing credential must exit 2: {stderr}");
    assert!(
        stderr.contains("CARGO_REGISTRIES_TERRAPHIM_TOKEN"),
        "the error must name the missing credential, got: {stderr}"
    );

    let (code, stderr) = run(Some("Bearer fake"), None);
    assert_eq!(code, 2, "a missing crate name must exit 2: {stderr}");
    assert!(
        stderr.contains("CRATE"),
        "the error must name the missing crate, got: {stderr}"
    );

    let (code, stderr) = run(Some("Bearer fake"), Some("terraphim_lsp"));
    assert_eq!(code, 1, "the owned crate must be refused: {stderr}");
    assert!(
        stderr.contains("terraphim-ai owns terraphim_lsp"),
        "the error must say who owns it, got: {stderr}"
    );

    let (code, stderr) = run(Some("Bearer fake"), Some("no_such_crate"));
    assert_eq!(
        code, 1,
        "a crate that is not in the workspace must be refused: {stderr}"
    );
    assert!(
        stderr.contains("crates/no_such_crate"),
        "the error must name the crate directory, got: {stderr}"
    );
}

/// The policy rule must actually reject the shapes the runner rejects.
#[test]
fn the_publish_workflow_policy_check_rejects_the_runner_rejected_shapes() {
    // A comment line in a `run:` block is what the runner named as the
    // rejected program (run 40470).
    let with_comment = r#"
jobs:
  publish:
    steps:
      - name: Publish
        run: |
          # Find the crate directory
          cargo publish -p x
"#;
    assert!(
        validate_publish_workflow_commands(with_comment).is_err(),
        "a multi-line run block must be rejected"
    );

    let with_expression = r#"
jobs:
  publish:
    steps:
      - name: Publish
        run: cargo publish -p "${{ inputs.crate }}"
"#;
    assert!(
        validate_publish_workflow_commands(with_expression).is_err(),
        "an expression in a run line must be rejected"
    );

    let with_unknown_program = r#"
jobs:
  publish:
    steps:
      - name: Publish
        run: find crates -name Cargo.toml
"#;
    assert!(
        validate_publish_workflow_commands(with_unknown_program).is_err(),
        "a program off the allowlist must be rejected"
    );

    let with_missing_script = r#"
jobs:
  publish:
    steps:
      - name: Publish
        run: bash ./scripts/release/not-there.sh
"#;
    assert!(
        validate_publish_workflow_commands(with_missing_script).is_err(),
        "a script that is not checked in must be rejected"
    );

    let compliant = r#"
jobs:
  publish:
    steps:
      - name: Publish
        run: bash ./scripts/release/publish-registry.sh
"#;
    assert!(
        validate_publish_workflow_commands(compliant).is_ok(),
        "a single bash line naming a checked-in script must pass"
    );
}

/// A file that still holds `unsafe` blocks, and how many.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnsafeSite {
    file: &'static str,
    count: usize,
}

/// The `unsafe` blocks the integration-test targets still need.
///
/// The library and binary targets are compiler-enforced
/// (`#![forbid(unsafe_code)]`, terraphim-clients#447), so only the test crates
/// - which are separate compilation units - can still hold `unsafe`.
///
/// Every entry is a known exception, and the list shrinks with the remediation
/// train.
///
/// Refs #447, #310.
const KNOWN_UNSAFE_SITES: &[UnsafeSite] = &[
    UnsafeSite {
        // The libc FFI the test server helper needs: one `unsafe extern`
        // block and four `unsafe` expressions.
        file: "crates/terraphim_agent/tests/support/server_process.rs",
        count: 5,
    },
    UnsafeSite {
        // The fork regression needs POSIX FFI in its separate integration-test
        // crate: one `unsafe extern` block and three `unsafe` expressions.
        file: "crates/terraphim_agent/tests/transaction_lock.rs",
        count: 4,
    },
    UnsafeSite {
        file: "crates/terraphim_update/tests/managed_mode_home_env.rs",
        count: 2,
    },
];

/// Count the `unsafe` items in a file.
///
/// An item is `unsafe` followed by whitespace and then `{`, `fn`, `impl`,
/// `trait` or `extern`. The word in prose and in the crate attribute
/// `#![forbid(unsafe_code)]` is not an item.
fn count_unsafe_items(text: &str) -> usize {
    let mut count = 0usize;
    let mut index = 0usize;
    while let Some(found) = text[index..].find("unsafe") {
        let start = index + found;
        index = start + "unsafe".len();

        // The word must start a token.
        if start > 0 {
            let previous = text.as_bytes()[start - 1];
            if previous.is_ascii_alphanumeric() || previous == b'_' {
                continue;
            }
        }
        let rest = text[index..].trim_start();
        if rest.starts_with('{')
            || rest.starts_with("fn")
            || rest.starts_with("impl")
            || rest.starts_with("trait")
            || rest.starts_with("extern")
        {
            count += 1;
        }
    }
    count
}

/// The counter must see the items and ignore the prose.
///
/// The crate attribute `#![forbid(unsafe_code)]` and the word in a comment are
/// not unsafe items; an identifier that merely starts with "unsafe" is not
/// one either.
#[test]
fn the_unsafe_counter_counts_items_and_ignores_prose() {
    assert_eq!(count_unsafe_items("unsafe { let x = 1; }"), 1);
    assert_eq!(count_unsafe_items("unsafe fn f() {}"), 1);
    assert_eq!(count_unsafe_items("unsafe impl Foo {}"), 1);
    assert_eq!(count_unsafe_items("unsafe extern \"C\" {}"), 1);
    assert_eq!(count_unsafe_items("#![forbid(unsafe_code)]"), 0);
    assert_eq!(count_unsafe_items("// no unsafe in this file"), 0);
    assert_eq!(count_unsafe_items("let unsafe_value = 1;"), 0);
    assert_eq!(count_unsafe_items("let x = unsafe { 1 };"), 1);
}

/// The `unsafe` items in a file, if it holds any.
fn collect_unsafe_sites(file: &Path, root: &Path) -> Option<(String, usize)> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return None;
    };
    let count = count_unsafe_items(&text);
    if count == 0 {
        return None;
    }
    let relative = file
        .strip_prefix(root)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/");
    Some((relative, count))
}

/// No new `unsafe` may appear in the integration-test targets.
///
/// The library and binary targets cannot grow one: the compiler refuses it
/// (`#![forbid(unsafe_code)]`). The test crates can, so this arm keeps their
/// exceptions visible and small.
///
/// Refs #447, #310.
#[test]
fn no_new_unsafe_sites() {
    let root = workspace_root();
    let files = workspace_rust_sources();

    let mut found: Vec<(String, usize)> = Vec::new();
    for file in &files {
        if let Some(site) = collect_unsafe_sites(file, &root) {
            found.push(site);
        }
    }
    found.sort();

    let expected: Vec<(String, usize)> = KNOWN_UNSAFE_SITES
        .iter()
        .map(|site| (site.file.to_string(), site.count))
        .collect();

    assert_eq!(
        found, expected,
        "the unsafe inventory under crates/ must match the allow-list exactly. \
         A new `unsafe` item needs an entry here (and a reason); an item that \
         disappeared needs its entry removed. Refs #447, #310."
    );
}

/// The scanner must find a site that is not on the allow-list.
///
/// Without this, the guard could pass by finding nothing at all.
/// The guard excludes **itself**, not every file that happens to share its
/// name (terraphim-clients#513).
///
/// The exclusion used to be by file name, so any file called `ci_guards.rs`
/// anywhere under `crates/` was dropped from the scan - and a new
/// environment-mutation site could hide behind that name.
#[test]
fn the_guard_excludes_only_its_own_file() {
    let scanned = workspace_rust_sources();
    let own = own_guard_path().expect("the guard file must be locatable");
    assert!(
        !scanned.iter().any(|path| {
            std::fs::canonicalize(path)
                .ok()
                .as_deref()
                .is_some_and(|path| path == own)
        }),
        "the guard file must be excluded from its own scan"
    );

    // A different file with the same name must still be scanned.
    let temp = tempfile::tempdir().expect("tempdir");
    let probe = temp.path().join("ci_guards.rs");
    std::fs::write(
        &probe,
        "fn demo() {\n    unsafe {\n        std::env::set_var(\"HOME\", \"/tmp\");\n    }\n}\n",
    )
    .expect("write probe file");

    let found = collect_env_mutation_sites(&probe, temp.path());

    assert_eq!(
        found,
        vec![("ci_guards.rs".to_string(), "env::set_var(", 1usize)],
        "a file with the guard's name must still be scanned"
    );
}

#[test]
fn env_mutation_scanner_reports_an_unlisted_site() {
    // The guard file quotes the forbidden literals, so the *walker* must leave
    // it out of the scan.
    let scanned = workspace_rust_sources();
    let own_name = Path::new(file!())
        .file_name()
        .expect("guard file name")
        .to_owned();
    assert!(
        !scanned
            .iter()
            .any(|path| path.file_name() == Some(own_name.as_os_str())),
        "the guard file must be excluded from its own scan"
    );

    let temp = tempfile::tempdir().expect("tempdir");
    let synthetic = temp.path().join("synthetic.rs");
    std::fs::write(
        &synthetic,
        "fn demo() {\n    unsafe {\n        std::env::set_var(\"HOME\", \"/tmp\");\n    }\n}\n",
    )
    .expect("write synthetic file");

    let found = collect_env_mutation_sites(&synthetic, temp.path());

    assert_eq!(
        found,
        vec![("synthetic.rs".to_string(), "env::set_var(", 1usize)],
        "the scanner must report an unlisted direct site"
    );
}

/// A toolchain drift must fail the guard in strict mode.
#[test]
#[should_panic(expected = "cargo-llvm-cov version drift")]
fn toolchain_drift_is_fatal_in_strict_mode() {
    assert_toolchain_matches("cargo-llvm-cov", "0.8.7", "0.8.5", true);
}

/// Outside strict mode the same drift is reported, not fatal, so a developer
/// machine with a different patch release keeps a green suite.
#[test]
fn toolchain_drift_is_only_reported_outside_strict_mode() {
    assert_toolchain_matches("cargo-llvm-cov", "0.8.7", "0.8.5", false);
    assert_toolchain_matches("cargo-nextest", "0.9.144", "0.9.144", false);
}

/// A test file that mutates `HOME` must hold exactly one test, or every test in
/// it must be `#[serial]`.
///
/// `std::env::set_var` is `unsafe` and not thread safe: a sibling test in the
/// same binary may read `HOME` while it is being replaced. `#[serial]` does
/// not close that hole - it excludes only other `#[serial]` tests that share
/// a key, not the unannotated siblings - so such a test lives in a one-test
/// binary instead (terraphim-clients#374). This arm keeps that property from
/// decaying when a second test is added to the file.
///
/// Only integration-test binaries are checked: a library's in-crate test
/// module cannot be moved into its own binary and is tracked separately.
#[test]
fn home_mutating_test_file_holds_a_single_test() {
    let root = workspace_root();
    let mut offenders: Vec<String> = Vec::new();

    for file in workspace_rust_sources() {
        let relative = file.strip_prefix(&root).unwrap_or(&file).to_string_lossy();
        if !relative.contains("/tests/") && !relative.starts_with("crates/terraphim_update/tests/")
        {
            continue;
        }
        if !relative.contains("tests/") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let mutates_home = text.contains("env::set_var(\"HOME\"")
            || text.contains("env::remove_var(\"HOME\"")
            || text.contains("set_env_var(\"HOME\"");
        if !mutates_home {
            continue;
        }
        let tests = text.matches("#[test]").count() + text.matches("#[tokio::test]").count();
        let serialized = text.matches("#[serial").count();
        // Every test in the file must be serialized, or the file must hold a
        // single test: `#[serial]` excludes the other serialized tests, and a
        // one-test binary has no siblings at all.
        if serialized < tests && tests > 1 {
            offenders.push(format!(
                "  {relative}: {tests} test(s), {serialized} of them `#[serial]`"
            ));
        }
    }

    assert!(
        offenders.is_empty(),
        "a test file that mutates HOME must contain exactly one test:\n{}\n\n\
         Mutating HOME is `unsafe` and not thread safe, and a sibling test in \
         the same binary reads it concurrently (terraphim-clients#374). Put \
         such a test in its own one-test binary, mark every test in the file \
         `#[serial]`, or inject the home root as a parameter instead of \
         setting the variable.",
        offenders.join("\n")
    );
}

/// The longest a stuck test may run before nextest kills it: period x
/// terminate-after plus the grace period. 60s x 2 + 10s = 130s today; see
/// `.config/nextest.toml`.
const NEXTEST_HANG_CEILING_SECS: f64 = 150.0;

/// A nextest duration (`"60s"`, `"2m"`, `"500ms"`) in seconds.
fn nextest_duration_secs(value: &toml::Value) -> Option<f64> {
    let text = value.as_str()?.trim();
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let scale = match unit.trim() {
        "ms" => 0.001,
        "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        _ => return None,
    };
    Some(number * scale)
}

/// Why `slow-timeout` fails to bound a test, or `None` when it does.
fn unbounded_slow_timeout(slow_timeout: Option<&toml::Value>) -> Option<String> {
    let Some(table) = slow_timeout.and_then(toml::Value::as_table) else {
        return Some(
            "slow-timeout must be a table with `period` and `terminate-after`; \
             a bare period only reports SLOW and never ends the test"
                .to_string(),
        );
    };
    let Some(period) = table.get("period").and_then(nextest_duration_secs) else {
        return Some("slow-timeout.period is missing or not a duration".to_string());
    };
    let Some(terminate_after) = table
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
    else {
        return Some("slow-timeout.terminate-after is missing".to_string());
    };
    // After the last period nextest sends SIGTERM and waits `grace-period`
    // (default 10s) before SIGKILL, so the grace counts towards the bound.
    let grace = match table.get("grace-period") {
        None => 10.0,
        Some(value) => match nextest_duration_secs(value) {
            Some(grace) => grace,
            None => return Some("slow-timeout.grace-period is not a duration".to_string()),
        },
    };
    let ceiling = period * terminate_after as f64 + grace;
    (terminate_after < 1 || ceiling > NEXTEST_HANG_CEILING_SECS).then(|| {
        format!(
            "slow-timeout ends a stuck test after {ceiling}s including the grace \
             period; the ceiling is {NEXTEST_HANG_CEILING_SECS}s"
        )
    })
}

/// #604: a stuck test once ran for 31 hours on a CI host. nextest puts every
/// test in its own process group, so the runner's step-timeout kill (which
/// targets the step shell's group) never reached it. The nextest hang ceiling
/// is the bound that does reach it: every profile and override must keep one,
/// and the coverage step must not switch to a profile this file cannot see.
#[test]
fn nextest_config_bounds_every_test() {
    let root = workspace_root();
    let path = root.join(".config/nextest.toml");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let config: toml::Value = toml::from_str(&text).expect("nextest.toml parses");
    let profiles = config
        .get("profile")
        .and_then(toml::Value::as_table)
        .expect("nextest.toml has [profile.*] tables");
    let default = profiles
        .get("default")
        .expect("nextest.toml has [profile.default]");

    let mut problems = Vec::new();
    if let Some(why) = unbounded_slow_timeout(default.get("slow-timeout")) {
        problems.push(format!("[profile.default]: {why}"));
    }
    for (name, profile) in profiles {
        // A profile without its own slow-timeout inherits the default's.
        if name != "default"
            && let Some(own) = profile.get("slow-timeout")
            && let Some(why) = unbounded_slow_timeout(Some(own))
        {
            problems.push(format!("[profile.{name}]: {why}"));
        }
        let overrides = profile
            .get("overrides")
            .and_then(toml::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for (index, rule) in overrides.iter().enumerate() {
            if let Some(own) = rule.get("slow-timeout")
                && let Some(why) = unbounded_slow_timeout(Some(own))
            {
                problems.push(format!("[[profile.{name}.overrides]] #{index}: {why}"));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "{} does not bound every test:\n{}",
        path.display(),
        problems.join("\n")
    );

    let workflow = std::fs::read_to_string(root.join(".gitea/workflows/native-ci.yml"))
        .expect("read native-ci.yml");
    let coverage = workflow
        .lines()
        .find(|line| line.contains("cargo llvm-cov nextest") && !line.contains("name:"))
        .expect("native-ci.yml runs cargo llvm-cov nextest");
    // Any token that selects a profile or a config file: `-P x`, `-Px`,
    // `--profile x`, `--profile=x`, `--config-file ...`.
    let selects_other = coverage.split_whitespace().any(|token| {
        token.starts_with("-P")
            || token.starts_with("--profile")
            || token.starts_with("--config-file")
    });
    assert!(
        !workflow.contains("NEXTEST_PROFILE") && !selects_other,
        "the coverage step must run nextest's default profile from \
         .config/nextest.toml so the ceiling above applies; it selects another \
         profile or config file:\n{coverage}"
    );
}
