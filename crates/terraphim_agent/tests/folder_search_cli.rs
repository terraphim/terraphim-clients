#[path = "support/host_isolation.rs"]
mod host_isolation;

use std::fs;
use std::path::Path;
use std::process::Output;

use serde_json::Value;
use tempfile::tempdir;

fn run(work: &Path, args: &[&str]) -> Output {
    host_isolation::isolated_command(env!("CARGO_BIN_EXE_terraphim-agent"))
        .current_dir(work)
        .env("HOME", work)
        .env("XDG_CONFIG_HOME", work.join("config"))
        .env("XDG_DATA_HOME", work.join("data"))
        .env("XDG_CACHE_HOME", work.join("cache"))
        .args(args)
        .output()
        .expect("run terraphim-agent")
}

#[test]
fn folder_search_preserves_passages_in_human_and_robot_output_without_configuration() {
    let workspace = tempdir().unwrap();
    let root = workspace.path();
    fs::create_dir(root.join("notes")).unwrap();
    fs::write(root.join("outside.md"), "Rollback lead").unwrap();
    fs::write(
        root.join("notes/handbook.txt"),
        "Intro\nThe rollback lead.\n",
    )
    .unwrap();
    fs::write(root.join("notes/role.md"), "The ROLLBACK LEAD.\n").unwrap();

    let output = run(
        root,
        &[
            "--robot",
            "--config",
            "missing.json",
            "search",
            "ROLLBACK LEAD",
            "--folder",
            "notes",
            "--limit",
            "2",
        ],
    );
    assert!(output.status.success(), "{:?}", output);
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["success"], true);
    assert_eq!(body["meta"]["query"], "ROLLBACK LEAD");
    assert_eq!(body["data"]["scope"], "folder");
    assert_eq!(body["data"]["folder"], "notes");
    assert_eq!(body["data"]["partial"], false);
    let hits = body["data"]["chunks"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    let hit = hits.iter().find(|h| h["source"] == "handbook.txt").unwrap();
    assert_eq!(hit["content"], "The rollback lead.");
    assert_eq!(hit["line_start"], 2);
    assert_eq!(hit["line_end"], 2);

    let output = run(
        root,
        &[
            "search",
            "rollback lead",
            "--folder",
            "notes",
            "--limit",
            "1",
        ],
    );
    assert!(output.status.success(), "{:?}", output);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("handbook.txt:2: The rollback lead."),
        "{stdout}"
    );
    assert!(stdout.contains("More matches"), "{stdout}");
}

#[test]
fn folder_search_distinguishes_empty_scope_errors_and_incompatible_options() {
    let workspace = tempdir().unwrap();
    let root = workspace.path();
    fs::create_dir(root.join("notes")).unwrap();
    let args = ["--robot", "search", "missing", "--folder", "notes"];
    let empty = run(root, &args);
    assert!(empty.status.success(), "{:?}", empty);
    let body: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(body["data"]["chunks"], serde_json::json!([]));
    assert_eq!(body["data"]["partial"], false);
    let mut strict = args.to_vec();
    strict.push("--fail-on-empty");
    assert_eq!(run(root, &strict).status.code(), Some(4));

    for args in [
        vec![
            "--robot", "search", "q", "--folder", "notes", "--limit", "0",
        ],
        vec!["--robot", "search", "   ", "--folder", "notes"],
    ] {
        let invalid = run(root, &args);
        assert_eq!(invalid.status.code(), Some(2));
        assert_eq!(
            serde_json::from_slice::<Value>(&invalid.stdout).unwrap()["success"],
            false
        );
    }

    let bad = run(
        root,
        &["--robot", "search", "missing", "--folder", "does-not-exist"],
    );
    assert_eq!(bad.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&bad.stdout).unwrap()["success"],
        false
    );
    assert_eq!(
        run(root, &["--server", "search", "q", "--folder", "notes"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(
            root,
            &["search", "q", "--folder", "notes", "--role", "Default"]
        )
        .status
        .code(),
        Some(2)
    );
}

#[test]
fn search_help_describes_the_limit_for_each_scope() {
    let workspace = tempdir().unwrap();
    let output = run(workspace.path(), &["search", "--help"]);
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let limit = help.split_once("--limit <LIMIT>").unwrap().1;
    let description = limit.split_once("--fail-on-empty").unwrap().0;
    assert!(description.contains("50 for folder search, 10 for role documents"));
    assert!(!description.contains("[default: 10]"));
}
