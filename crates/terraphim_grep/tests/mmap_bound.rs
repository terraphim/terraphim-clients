//! fff-search reads any file of 256 KiB or more (its Linux
//! `FRESH_MMAP_THRESHOLD`) through a fresh memory map on a cache miss, and a
//! concurrent truncation of a mapped file raises SIGBUS. terraphim-grep
//! searches files up to one byte under that size and reports the rest as
//! skipped (terraphim/terraphim-ai#3720, fff-search option 1).
//!
//! Spawns the compiled binary via `CARGO_BIN_EXE_terraphim-grep`.

use std::path::Path;
use std::process::Command;

const MMAP_THRESHOLD: usize = 256 * 1024;

fn grep_binary() -> &'static str {
    env!("CARGO_BIN_EXE_terraphim-grep")
}

fn search(query: &str, root: &Path) -> std::process::Output {
    search_with(query, root, &[])
}

fn search_with(query: &str, root: &Path, extra: &[&str]) -> std::process::Output {
    Command::new(grep_binary())
        .args(extra)
        .args([
            "--search-only",
            query,
            "--json",
            "--haystack",
            "code",
            "--paths",
            root.to_str().unwrap(),
        ])
        .env("RUST_LOG", "error")
        .env_remove("OPENROUTER_API_KEY")
        .output()
        .expect("failed to run terraphim-grep")
}

/// A text file of exactly `size` bytes whose first line holds `needle`.
fn text_file_of(path: &Path, needle: &str, size: usize) {
    let mut body = format!("// {needle}\n").into_bytes();
    while body.len() < size {
        body.extend_from_slice(b"// filler line\n");
    }
    body.truncate(size);
    std::fs::write(path, body).unwrap();
}

fn sources(json: &serde_json::Value) -> Vec<String> {
    let mut sources: Vec<String> = json["chunks"]
        .as_array()
        .expect("chunks array")
        .iter()
        .map(|chunk| chunk["source"].as_str().unwrap().to_string())
        .collect();
    sources.sort();
    sources.dedup();
    sources
}

#[test]
fn files_at_the_mmap_threshold_are_skipped_and_reported() {
    let root = tempfile::tempdir().unwrap();
    text_file_of(&root.path().join("small.rs"), "needle_target", 64);
    text_file_of(
        &root.path().join("edge.rs"),
        "needle_target",
        MMAP_THRESHOLD - 1,
    );
    text_file_of(&root.path().join("big.rs"), "needle_target", MMAP_THRESHOLD);

    let output = search("needle_target", root.path());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("JSON output");
    assert_eq!(sources(&json), ["edge.rs", "small.rs"], "{stdout}");
    assert_eq!(
        json["skipped_files"],
        serde_json::json!(["big.rs"]),
        "{stdout}"
    );
}

#[test]
fn text_output_names_the_skipped_files() {
    let root = tempfile::tempdir().unwrap();
    text_file_of(&root.path().join("small.rs"), "needle_target", 64);
    text_file_of(&root.path().join("big.rs"), "needle_target", MMAP_THRESHOLD);

    let output = Command::new(grep_binary())
        .args([
            "--search-only",
            "needle_target",
            "--haystack",
            "code",
            "--paths",
            root.path().to_str().unwrap(),
        ])
        .env("RUST_LOG", "error")
        .env_remove("OPENROUTER_API_KEY")
        .output()
        .expect("failed to run terraphim-grep");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout
            .contains("=== Skipped: 1 file(s) of 256 KiB or more, not searched ===\n  - big.rs\n"),
        "{stdout}"
    );
}

/// A large file is truncated and rewritten in a loop while terraphim-grep
/// searches its directory. Were the file memory-mapped, a read past the new
/// end would kill the process with SIGBUS; every run must instead exit 0 and
/// still find the small file. `--max-results 10000`: with the default 50, the
/// large file's matches (when the walk reads it mid-rewrite, while small)
/// filled the results and `small.rs` dropped out (run 11 on bigbox,
/// 2026-12-12; terraphim-clients#623 is the same behaviour in the tools). One
/// file may fill the whole limit since terraphim-clients#676, and `big.rs`
/// sorts first. Below 256 KiB it holds at most 7,944 matches, so 10,000 always
/// leaves room for `small.rs`.
/// Searches per run. Each search hits the truncation race only sometimes, so
/// this is a stress test, not a deterministic guard (the threshold tests
/// above are). Planted negative on bigbox, 2026-12-12, size guard removed:
/// 25 searches failed 15 of 20 runs; 150 searches failed 20 of 20 (two
/// rounds of 10). With the guard: 10 of 10 passed at both counts.
const SEARCHES: usize = 150;

#[test]
fn search_survives_concurrent_truncation_of_a_large_file() {
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = tempfile::tempdir().unwrap();
    text_file_of(&root.path().join("small.rs"), "needle_target", 64);
    let big = root.path().join("big.rs");
    let mut body = Vec::new();
    while body.len() < 8 * 1024 * 1024 {
        body.extend_from_slice(b"// needle_target in a large file\n");
    }
    std::fs::write(&big, &body).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let stop = Arc::clone(&stop);
        let big = big.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let mut file = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
                file.set_len(0).unwrap();
                file.write_all(&body).unwrap();
            }
        })
    };
    for run in 0..SEARCHES {
        let output = search_with("needle_target", root.path(), &["--max-results", "10000"]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(0),
            "run {run}: {:?}\nstdout: {stdout}\nstderr: {stderr}",
            output.status
        );
        let json: serde_json::Value = serde_json::from_str(&stdout).expect("JSON output");
        assert!(
            sources(&json).iter().any(|s| s == "small.rs"),
            "run {run}: {stdout}"
        );
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
}
