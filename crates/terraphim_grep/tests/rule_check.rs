//! `terraphim-grep --rule` with the repository's own no-test-sleeps rule,
//! against real trees.
#![cfg(feature = "code-search")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

fn rule_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.terraphim/rules/no-test-sleeps.json")
}

/// A git repository to check.
struct Tree(TempDir);

impl Tree {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("temporary directory");
        let status = Command::new("git")
            .args(["init", "-q"])
            .arg(directory.path())
            .status()
            .expect("run git init");
        assert!(status.success(), "git init failed");
        Self(directory)
    }

    fn with(path: &str, text: &str) -> Self {
        let tree = Self::new();
        tree.write(path, text);
        tree
    }

    fn write(&self, path: &str, text: &str) {
        let file = self.0.path().join(path);
        fs::create_dir_all(file.parent().expect("parent")).expect("create directories");
        fs::write(file, text).expect("write file");
    }

    fn check_with(&self, rule: &Path) -> Output {
        // Not the tree itself: the engine refuses to search a home directory.
        let home = tempfile::tempdir().expect("temporary home");
        Command::new(env!("CARGO_BIN_EXE_terraphim-grep"))
            .arg("--rule")
            .arg(rule)
            .arg("--paths")
            .arg(self.0.path())
            // The check must not depend on anyone's configuration.
            .env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .current_dir(self.0.path())
            .output()
            .expect("run terraphim-grep")
    }

    /// The findings, as `path:line` in order, of a check that must fail.
    fn findings(&self) -> Vec<String> {
        let output = self.check_with(&rule_file());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        stderr
            .lines()
            .filter_map(|line| line.split_once(": sleep in test code: "))
            .map(|(location, _)| location.to_string())
            .collect()
    }

    fn assert_accepted(&self) {
        let output = self.check_with(&rule_file());
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn assert_refused(&self, rule: &Path, reason: &str) {
        let output = self.check_with(rule);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(reason), "{reason}: {stderr}");
    }
}

#[test]
fn flags_each_call_and_import_spelling() {
    for line in [
        "fn f() { std::thread::sleep(d); }",
        "fn f() { thread::sleep(d); }",
        "async fn f() { tokio::time::sleep(d).await; }",
        "async fn f() { async_std::task::sleep(d).await; }",
        "async fn f() { tokio::time::sleep_until(at).await; }",
        "fn f() { sleep(d); }",
        "use std::thread::sleep;",
        "use tokio::time::{sleep as pause, Duration};",
        "fn f() { tokio::select! { _ = tokio::time::sleep(d) => {} } }",
    ] {
        let tree = Tree::with("crates/a/tests/t.rs", line);
        assert_eq!(tree.findings(), ["crates/a/tests/t.rs:1"], "{line}");
    }
}

#[test]
fn flags_shell_sleeps_in_string_literals() {
    for line in include_str!("fixtures/rule_check/shell_sleeps.txt").lines() {
        let tree = Tree::with("tests/t.rs", &format!("fn f() {{ {line} }}\n"));
        assert_eq!(tree.findings(), ["tests/t.rs:1"], "{line}");
    }
}

#[test]
fn flags_a_renamed_import_split_over_lines() {
    for (path, text, line) in [
        (
            "tests/t.rs",
            "use std::thread::{\n    sleep as wait,\n    Duration,\n};\n",
            2,
        ),
        (
            "tests/t.rs",
            "use std::{\n    thread::{\n        sleep as wait,\n    },\n};\n",
            3,
        ),
        (
            "crates/a/src/lib.rs",
            "#[cfg(test)]\nmod t {\n    use tokio::time::{\n        sleep_until as at,\n    };\n}\n",
            4,
        ),
    ] {
        let tree = Tree::with(path, text);
        assert_eq!(tree.findings(), [format!("{path}:{line}")], "{text}");
    }
}

#[test]
fn flags_an_alias_imported_outside_the_test_region() {
    let tree = Tree::with(
        "crates/a/src/lib.rs",
        "use std::thread::sleep as delay;\n\n#[test]\nfn waits() {\n    delay(d);\n}\n",
    );
    assert_eq!(tree.findings(), ["crates/a/src/lib.rs:5"]);
}

#[test]
fn flags_a_call_split_before_its_parenthesis() {
    for (text, line) in [
        ("fn f() {\n    std::thread::sleep\n        (d);\n}\n", 2),
        ("fn f() {\n    std::thread::sleep // why\n    (d);\n}\n", 2),
        (
            "use std::thread::sleep as delay;\nfn f() {\n    delay\n    (d);\n}\n",
            3,
        ),
    ] {
        let tree = Tree::with("tests/t.rs", text);
        let found = tree.findings();
        assert!(
            found.contains(&format!("tests/t.rs:{line}")),
            "{text}: {found:?}"
        );
    }
}

#[test]
fn accepts_an_alias_used_only_by_production_code() {
    Tree::with(
        "crates/a/src/lib.rs",
        "use std::thread::sleep as delay;\nfn run() { delay(d); }\n\
         #[cfg(test)]\nmod tests {\n\
         fn f() { clock.delay(d); other::delay(d); }\n\
         fn delay(d: Duration) {}\n}\n",
    )
    .assert_accepted();
}

#[test]
fn accepts_clock_methods_comments_and_strings() {
    Tree::with(
        "crates/a/tests/t.rs",
        "//! sleep(d)\n// thread::sleep(d)\n/* sleep(d) */\n/// thread::sleep(d)\n\
         fn f() { clock.sleep(d); clock.sleep_async(d); log(\"thread::sleep(d)\"); }\n\
         fn sleep(&self, d: Duration) {}\n",
    )
    .assert_accepted();
}

#[test]
fn production_code_is_checked_only_inside_test_items() {
    let production = "fn run() { let c = '{'; let s = \"}\"; thread::sleep(d); }\n";
    Tree::with("crates/a/src/lib.rs", production).assert_accepted();

    for attribute in [
        "#[cfg(test)]",
        "#[cfg(all(unix, test))]",
        "#[tokio::test]",
        "#[test]",
    ] {
        let tree = Tree::with(
            "crates/a/src/lib.rs",
            &format!("{production}{attribute}\nfn f() {{ thread::sleep(d); }}\n{production}"),
        );
        assert_eq!(tree.findings(), ["crates/a/src/lib.rs:3"], "{attribute}");
    }
}

#[test]
fn flags_live_clock_and_sleeps_in_blood_tests_only() {
    let live = "provide { std.sys.Clock.Live } { () }\n";
    Tree::with("src/main.blood", live).assert_accepted();
    Tree::with("test_a.blood", "provide { std.sys.Clock.Test } { () }\n").assert_accepted();
    for text in [live, "sleep(d)\n", "Clock.sleep(d)\n"] {
        let tree = Tree::with("test_a.blood", text);
        assert_eq!(tree.findings(), ["test_a.blood:1"], "{text}");
    }
}

#[test]
fn allow_list_admits_the_backlog_and_nothing_more() {
    let body = "fn f() {\n    thread::sleep(d);\n}\n";
    let tree = Tree::with("tests/t.rs", body);
    tree.write(
        ".ci/test-sleep-allowlist.txt",
        "# why\n1\ttests/t.rs\tthread::sleep(d);\n",
    );
    tree.assert_accepted();

    tree.write(
        "tests/t.rs",
        &format!("{body}{}", body.replace("f()", "g()")),
    );
    assert_eq!(tree.findings(), ["tests/t.rs:5"], "a second copy is new");

    tree.write("tests/t.rs", "fn f() {}\n");
    tree.assert_refused(&rule_file(), "stale entry");
}

#[test]
fn untracked_files_are_checked_and_ignored_ones_are_not() {
    let tree = Tree::with(".gitignore", "target/\n");
    tree.write("target/tests/t.rs", "fn f() { thread::sleep(d); }\n");
    tree.write("tests/._t.rs", "fn f() { thread::sleep(d); }\n");
    tree.assert_accepted();
}

#[test]
fn an_incomplete_search_fails_the_check() {
    let tree = Tree::with("tests/t.rs", "// sleep\n// sleep\n// sleep\n");
    tree.assert_accepted();
    let rule = fs::read_to_string(rule_file()).expect("read rule");
    tree.write(
        "rule.json",
        &rule.replacen('{', "{\n  \"max_matches\": 1,", 1),
    );
    tree.assert_refused(&tree.0.path().join("rule.json"), "truncated");
}

#[test]
fn a_file_too_large_to_search_fails_the_check() {
    let tree = Tree::with("tests/t.rs", &"// padding\n".repeat(30_000));
    tree.assert_refused(&rule_file(), "too large to search");
}

#[test]
fn a_file_that_does_not_tokenise_fails_the_check() {
    let tree = Tree::with("tests/t.rs", "fn f() { sleep(d);\n");
    tree.assert_refused(&rule_file(), "cannot tokenise");
}

#[test]
fn a_missing_rule_fails_the_check() {
    let tree = Tree::new();
    tree.assert_refused(&tree.0.path().join("absent.json"), "cannot read rule");
}
