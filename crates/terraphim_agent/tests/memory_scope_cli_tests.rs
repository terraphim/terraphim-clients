//! `terraphim-agent memory scope` output, pinned when the command moved onto
//! `terraphim_memory::memory::scope` (terraphim-clients#571).
//!
//! The binary runs against role and project directories in a disposable user
//! profile. The expected lines are the ones the command printed before the move.

use std::path::{Path, PathBuf};
use std::process::Command;

mod support;
use support::cli_test_env::set_hermetic_env;

/// The platform's configuration directory under the child process's isolated HOME.
fn kg_dir(root: &Path) -> PathBuf {
    let config = if cfg!(target_os = "macos") {
        "home/Library/Application Support"
    } else {
        "home/.config"
    };
    root.join(config).join("terraphim/kg")
}

fn scope(root: &Path, extra: &[&str]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cmd.args(["memory", "scope"]).args(extra);
    set_hermetic_env(&mut cmd, root).expect("hermetic env");
    let output = cmd.output().expect("failed to run terraphim-agent");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "memory scope failed.\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

#[test]
fn scope_reports_role_and_project_graphs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let kg = kg_dir(root);
    std::fs::create_dir_all(kg.join("engineer")).unwrap();
    std::fs::create_dir_all(kg.join("projects/bot")).unwrap();
    std::fs::write(kg.join("notes.md"), "not a graph").unwrap();

    let summary = scope(root, &["--role", "Engineer"]);
    assert_eq!(
        summary,
        format!(
            "Memory scope:\n  role: Engineer\n  KG directory: {}\n  role KGs found: 2\n",
            kg.display()
        )
    );

    let check = scope(root, &["--check"]);
    let lines: Vec<&str> = check.lines().collect();
    assert_eq!(
        lines.first(),
        Some(&"Memory scope --check: verifying no permissioned items in public locations")
    );
    assert_eq!(
        lines.last(),
        Some(&"  no permissioned items detected in public locations")
    );
    let mut middle = lines[1..lines.len() - 1].to_vec();
    middle.sort_unstable();
    let role = format!("  found role KG: {}", kg.join("engineer").display());
    let project = format!("  found project KG: {}", kg.join("projects/bot").display());
    assert_eq!(middle, vec![project.as_str(), role.as_str()]);
}

#[test]
fn scope_without_a_kg_directory_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let kg = kg_dir(root);

    assert_eq!(
        scope(root, &[]),
        "Memory scope:\n  No KG directory configured\n"
    );
    assert_eq!(
        scope(root, &["--check"]),
        format!(
            "Memory scope --check: verifying no permissioned items in public locations\n  no KG directory found at {}\n",
            kg.display()
        )
    );
}
