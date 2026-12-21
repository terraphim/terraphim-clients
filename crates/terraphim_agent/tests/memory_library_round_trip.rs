//! Round trip between the `terraphim_memory` library and the
//! `terraphim-agent` CLI over one on-disk store (terraphim-clients#571).
//!
//! A memory item captured through the library is returned by
//! `terraphim-agent memory retrieve`, and an item captured by `terraphim-agent
//! memory capture` is returned by the library's `Memory::retrieve`. The same
//! holds for learnings through `learn capture` and `learn query`.
//!
//! The binary runs under the hermetic environment from
//! `support::cli_test_env`: its store is `<root>/data`, the
//! `TERRAPHIM_DEFAULT_DATA_PATH` it is given, and its role's knowledge graph
//! is `tests/test_kg/`. The library opens the same directory explicitly. No
//! mocks: both sides read the files the other wrote.

use std::path::{Path, PathBuf};
use std::process::Command;

use terraphim_memory::learnings::{LearningCaptureConfig, Learnings, build_kg_thesaurus_with_hash};
use terraphim_memory::{Capture, Memory, TrustLevel};
use terraphim_types::RoleName;

mod support;
use support::cli_test_env::{create_hermetic_root, set_hermetic_env};

/// Names the fixture graph's one concept, `trash`, twice (`rm -rf` and
/// `rm -r`). An item needs two concept matches to be indexed at all.
const TRASH_LESSON: &str =
    "Never rm -rf the build directory; use rm -r on the cache only after a backup";

fn run(root: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cmd.args(args);
    set_hermetic_env(&mut cmd, root).expect("hermetic env");
    let output = cmd.output().expect("failed to run terraphim-agent");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "terraphim-agent {args:?} failed.\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

fn data_dir(root: &Path) -> PathBuf {
    root.join("data")
}

fn retrieved_ids(root: &Path, query: &str) -> Vec<String> {
    let stdout = run(root, &["--format", "json", "memory", "retrieve", query]);
    let value: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("memory retrieve must print JSON: {e}\n{stdout}"));
    value["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|item| item["id"].as_str().expect("item id").to_owned())
        .collect()
}

fn fixture_kg() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/test_kg")
}

#[test]
fn memory_captured_by_the_library_is_retrieved_by_the_cli() {
    let root = create_hermetic_root().unwrap();
    let memory = Memory::open(&data_dir(&root)).unwrap();
    let saved = memory
        .capture(&Capture::new(TRASH_LESSON).provenance("library"))
        .unwrap();

    let ids = retrieved_ids(&root, "rm -rf");

    assert_eq!(ids, vec![saved.id]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn memory_captured_by_the_cli_is_retrieved_by_the_library() {
    let root = create_hermetic_root().unwrap();
    let stdout = run(
        &root,
        &[
            "--format",
            "json",
            "memory",
            "capture",
            "--content",
            TRASH_LESSON,
            "--provenance-tag",
            "cli",
        ],
    );
    let captured: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let id = captured["memory_id"].as_str().unwrap().to_owned();
    let (thesaurus, _) = build_kg_thesaurus_with_hash(&fixture_kg()).expect("fixture thesaurus");

    let retrieval = Memory::open(&data_dir(&root))
        .unwrap()
        .retrieve(&RoleName::new("fixture"), thesaurus, "rm -rf", None, None)
        .unwrap();

    assert_eq!(retrieval.store_size, 1);
    assert_eq!(retrieval.hits.len(), 1);
    let hit = &retrieval.hits[0];
    assert_eq!(hit.item.id, id);
    assert_eq!(hit.source.provenance_tag.as_deref(), Some("cli"));
    assert_eq!(
        hit.source.store_path,
        data_dir(&root)
            .canonicalize()
            .unwrap()
            .join("terraphim/evolution/cli-agent.json")
    );
    assert_eq!(hit.concepts, vec!["trash".to_string()]);
    assert_eq!(hit.trust, TrustLevel::L1);
    let _ = std::fs::remove_dir_all(&root);
}

/// The CLI's global learnings directory under the hermetic data path. The
/// project directory's parent does not exist, so the library selects the
/// global one too, with or without the environment override.
fn learnings(root: &Path) -> Learnings {
    Learnings::new(LearningCaptureConfig::new(
        root.join("no-project/learnings"),
        data_dir(root).join("terraphim/learnings"),
    ))
}

#[test]
fn learnings_round_trip_between_the_library_and_the_cli() {
    let root = create_hermetic_root().unwrap();

    learnings(&root)
        .capture("git push --force origin main", "remote: rejected", 1)
        .unwrap();
    let listed = run(&root, &["learn", "query", "git push --force"]);
    assert!(
        listed.contains("git push --force origin main"),
        "the CLI must list the library's learning:\n{listed}"
    );

    run(
        &root,
        &[
            "learn",
            "capture",
            "cargo publsh",
            "--error",
            "no such command: publsh",
        ],
    );
    let hits = learnings(&root).query("cargo publsh", false).unwrap();
    assert_eq!(hits.len(), 1, "the library must find the CLI's learning");
    assert_eq!(hits[0].trust, TrustLevel::L1);
    let _ = std::fs::remove_dir_all(&root);
}
