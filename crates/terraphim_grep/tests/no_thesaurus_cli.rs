//! Integration test: terraphim-grep works without a knowledge-graph thesaurus.
//!
//! Verifies that the CLI falls back to `fff-search` enhanced grep mode when no
//! thesaurus is available, returning valid JSON results with empty concepts.

use std::process::Command;

#[test]
fn cli_runs_without_thesaurus() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    // Pin project discovery and the neighbouring docs/src lookup inside the
    // fixture, even when the system temporary directory belongs to a project.
    let project = tmp.path().join("workspace/checkout");
    std::fs::create_dir_all(project.join(".terraphim")).unwrap();
    let file_path = project.join("sample.rs");
    std::fs::write(&file_path, "fn search_target() { /* found */ }\n").unwrap();

    let bin = env!("CARGO_BIN_EXE_terraphim-grep");

    let output = Command::new(bin)
        .current_dir(&project)
        .env("HOME", tmp.path())
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env_remove("TERRAPHIM_CONFIG")
        .args([
            "search_target",
            "--json",
            "--haystack",
            "code",
            "--paths",
            project.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run terraphim-grep");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        output.status.success(),
        "terraphim-grep should succeed without a thesaurus\nstdout: {stdout}\nstderr: {stderr}"
    );

    let result: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout should be valid JSON");

    assert!(
        result.get("chunks").is_some(),
        "JSON result should contain chunks"
    );
    let chunks = result["chunks"].as_array().expect("chunks is an array");
    assert!(
        !chunks.is_empty(),
        "expected at least one fff-search chunk without thesaurus"
    );

    let concepts = result["concepts"].as_array().expect("concepts is an array");
    assert!(
        concepts.is_empty(),
        "expected empty KG concepts without thesaurus"
    );

    assert_eq!(
        result["stats"]["kg_hits"].as_u64(),
        Some(0),
        "kg_hits should be zero"
    );
}

#[test]
fn cli_help_lists_update_commands() {
    let bin = env!("CARGO_BIN_EXE_terraphim-grep");

    let output = Command::new(bin)
        .arg("--help")
        .output()
        .expect("failed to run terraphim-grep --help");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "terraphim-grep --help should succeed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("check-update"),
        "help should list check-update command\n{stdout}"
    );
    assert!(
        stdout.contains("update"),
        "help should list update command\n{stdout}"
    );
}
