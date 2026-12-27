//! The words `update`, `check-update` and `help` are queries whenever another
//! argument stands with them (terraphim-clients#677).
//!
//! The bare `update` and `check-update` forms are never spawned here: they run
//! the updater. They are covered by the unit tests of the decision function.

use std::process::{Command, Output};

use tempfile::TempDir;

/// An address nothing listens on, so that a regression which reaches the
/// updater cannot contact a release server.
const DEAD_ENDPOINT: &str = "http://127.0.0.1:9";

fn fixture() -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    let project = tmp.path().join("workspace/checkout");
    std::fs::create_dir_all(project.join(".terraphim")).expect("project dir");
    std::fs::write(
        project.join("notes.txt"),
        "how to update the index\nrun check-update first\nask for help here\n",
    )
    .expect("fixture file");
    tmp
}

fn run_grep(tmp: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_terraphim-grep"))
        .current_dir(tmp.path().join("workspace/checkout"))
        .env("HOME", tmp.path())
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env_remove("TERRAPHIM_CONFIG")
        .env("TERRAPHIM_UPDATE_BASE_URL", DEAD_ENDPOINT)
        .env("HTTPS_PROXY", DEAD_ENDPOINT)
        .env("ALL_PROXY", DEAD_ENDPOINT)
        .args(args)
        .output()
        .expect("failed to run terraphim-grep")
}

fn assert_finds(tmp: &TempDir, word: &str, args: &[&str]) {
    let output = run_grep(tmp, args);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("notes.txt") && stdout.contains(word),
        "{args:?} must return the passage holding {word:?}\nstdout: {stdout}"
    );
}

/// The word before the flags, between them and after them.
fn assert_word_is_a_query(word: &str) {
    let tmp = fixture();
    for args in [
        &[word, "--search-only", "--paths", "."][..],
        &["--search-only", word, "--paths", "."],
        &["--paths", ".", "--search-only", word],
        &["-n", "5", word],
        &["--json", word],
    ] {
        assert_finds(&tmp, word, args);
    }
}

#[test]
fn update_is_a_query_beside_other_arguments() {
    assert_word_is_a_query("update");
}

#[test]
fn check_update_is_a_query_beside_other_arguments() {
    assert_word_is_a_query("check-update");
}

#[test]
fn help_is_a_query_beside_other_arguments() {
    assert_word_is_a_query("help");
}

#[test]
fn double_dash_searches_for_a_reserved_word() {
    let tmp = fixture();
    for word in ["update", "check-update", "help"] {
        assert_finds(&tmp, word, &["--", word]);
    }
}

#[test]
fn bare_help_prints_the_help_text() {
    let tmp = fixture();
    let bare = run_grep(&tmp, &["help"]);
    let flag = run_grep(&tmp, &["--help"]);
    assert_eq!(bare.status.code(), Some(0));
    assert_eq!(bare.stdout, flag.stdout);
}

#[test]
fn help_explains_the_reserved_words() {
    let tmp = fixture();
    let output = run_grep(&tmp, &["--help"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "commands only when given alone",
        "terraphim-grep -- update",
        "--self-update",
        "--check-update",
    ] {
        assert!(
            stdout.contains(expected),
            "--help must mention {expected:?}\n{stdout}"
        );
    }
}

#[test]
fn update_flags_refuse_a_query_and_search_flags() {
    let tmp = fixture();
    for args in [
        &["--self-update", "zebra"][..],
        &["--check-update", "zebra"],
        &["--self-update", "--search-only"],
        &["--check-update", "--paths", "."],
        &["--self-update", "--check-update"],
    ] {
        let output = run_grep(&tmp, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains("cannot be used with"), "{args:?}: {stderr}");
    }
}
