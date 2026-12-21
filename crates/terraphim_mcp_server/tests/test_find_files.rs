use std::sync::Arc;

use serde_json::json;
use terraphim_config::{ConfigBuilder, ConfigState};
use terraphim_file_search::kg_scorer::KgPathScorer;
use terraphim_mcp_server::McpServer;
use terraphim_tools::{ToolContext, ToolRegistry};
use terraphim_types::{NormalizedTerm, NormalizedTermValue, Thesaurus};

/// Build a minimal ConfigState for testing (no live services needed).
async fn minimal_config_state() -> Arc<ConfigState> {
    let mut config = ConfigBuilder::default()
        .build()
        .expect("default config builds");
    let state = ConfigState::new(&mut config)
        .await
        .expect("ConfigState from default config");
    Arc::new(state)
}

fn thesaurus_with_terms(name: &str, terms: &[(u64, &str)]) -> Thesaurus {
    let mut t = Thesaurus::new(name.to_string());
    for (id, val) in terms {
        let key = NormalizedTermValue::from(val.to_string());
        let term = NormalizedTerm {
            id: *id,
            value: NormalizedTermValue::from(val.to_string()),
            display_value: None,
            url: None,
            action: None,
            priority: None,
            trigger: None,
            pinned: false,
        };
        t.insert(key, term);
    }
    t
}

/// find_files without a KG scorer returns results sorted by fuzzy score alone.
#[tokio::test]
async fn find_files_no_scorer_returns_results() {
    let config_state = minimal_config_state().await;
    let service = McpServer::builder(
        ToolRegistry::with_builtin_tools(),
        ToolContext::new().with_config_state(config_state),
    )
    .build();

    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let result = service
        .call(
            "terraphim_find_files",
            json!({"query": "lib.rs", "path": source, "limit": 5}),
        )
        .await
        .expect("find_files should succeed");

    assert!(
        !result.is_error.unwrap_or(false),
        "expected success, got: {:?}",
        result.content
    );

    // At least the summary line
    assert!(
        !result.content.is_empty(),
        "expected at least one content item"
    );

    // The summary should mention files found
    let summary = result.content[0].as_text().unwrap_or("");
    assert!(
        summary.contains("lib.rs") || summary.contains("Found"),
        "unexpected summary: {summary}"
    );
}

/// find_files with a KG scorer boosts paths that match KG terms.
#[tokio::test]
async fn find_files_with_kg_scorer_boosts_matching_paths() {
    let config_state = minimal_config_state().await;

    // Build a thesaurus that recognises "mcp_server" - files under
    // crates/terraphim_mcp_server/ should be boosted. (The original test
    // used "automata", pointing at a crates/terraphim_automata/ directory
    // that does not exist in this workspace; Refs #142.)
    let thesaurus = thesaurus_with_terms("test", &[(1, "mcp_server")]);
    let scorer = Arc::new(KgPathScorer::new(thesaurus));
    let service = McpServer::builder(
        ToolRegistry::with_builtin_tools(),
        ToolContext::new()
            .with_config_state(config_state)
            .with_kg_scorer(scorer),
    )
    .build();

    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");

    let result = service
        .call(
            "terraphim_find_files",
            json!({"query": "lib", "path": source, "limit": 10}),
        )
        .await
        .expect("find_files should succeed");

    assert!(
        !result.is_error.unwrap_or(false),
        "expected success, got: {:?}",
        result.content
    );

    // Verify we got results back
    assert!(result.content.len() > 1, "expected results beyond summary");

    // At least one result should reference mcp_server (boosted to top)
    let has_mcp_server = result
        .content
        .iter()
        .any(|c| c.as_text().is_some_and(|text| text.contains("mcp_server")));
    assert!(
        has_mcp_server,
        "expected mcp_server-path file in top results; got: {:?}",
        result.content
    );
}

/// find_files with a non-existent path returns an error result.
#[tokio::test]
async fn find_files_invalid_path_returns_error() {
    let config_state = minimal_config_state().await;
    let service = McpServer::builder(
        ToolRegistry::with_builtin_tools(),
        ToolContext::new().with_config_state(config_state),
    )
    .build();

    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    let result = service
        .call(
            "terraphim_find_files",
            json!({"query": "anything", "path": missing}),
        )
        .await;

    // Should return a tool error for a missing directory
    assert!(
        result.is_err(),
        "expected Err for non-existent path, got Ok"
    );
}

// ── terraphim_grep tests ─────────────────────────────────────────────────────

/// grep_files returns content matches (file:line:text) for a pattern that
/// exists in the workspace source code.
#[tokio::test]
async fn grep_files_returns_content_matches() {
    let config_state = minimal_config_state().await;
    let service = McpServer::builder(
        ToolRegistry::with_builtin_tools(),
        ToolContext::new().with_config_state(config_state),
    )
    .build();

    // The workspace also contains the concurrent non-UTF-8 fixture under TMPDIR.
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    // "fn new(" is a safe pattern that appears in many Rust source files.
    let result = service
        .call(
            "terraphim_grep",
            json!({"query": "fn new(", "path": source, "limit": 10}),
        )
        .await
        .expect("grep_files should succeed");

    assert!(
        !result.is_error.unwrap_or(false),
        "expected success, got: {:?}",
        result.content
    );

    // At least the summary line
    assert!(
        !result.content.is_empty(),
        "expected at least one content item"
    );

    // Summary should mention files/matches
    let summary = result.content[0].as_text().unwrap_or("");
    assert!(
        summary.contains("Found") || summary.contains("match"),
        "unexpected summary: {summary}"
    );

    // When matches exist, each result line should contain a colon (file:line:text)
    if result.content.len() > 1 {
        let first_match = result.content[1].as_text().unwrap_or("");
        assert!(
            first_match.contains(':'),
            "expected file:line:content format, got: {first_match}"
        );
    }
}

/// grep_files with output_mode="files" returns unique file paths only.
#[tokio::test]
async fn grep_files_files_mode_returns_paths() {
    let config_state = minimal_config_state().await;
    let service = McpServer::builder(
        ToolRegistry::with_builtin_tools(),
        ToolContext::new().with_config_state(config_state),
    )
    .build();

    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    let result = service
        .call(
            "terraphim_grep",
            json!({"query": "pub fn", "path": source, "limit": 5, "output_mode": "files"}),
        )
        .await
        .expect("grep_files should succeed");

    assert!(
        !result.is_error.unwrap_or(false),
        "expected success, got: {:?}",
        result.content
    );

    // File-path lines should not contain line-number format (no two colons)
    // but may contain one colon on Windows paths — just check they look like paths.
    for item in result.content.iter().skip(1) {
        if let Some(text) = item.as_text() {
            // Each returned path should end with a known extension or be a path fragment
            assert!(!text.is_empty(), "expected non-empty file path line");
        }
    }
}

/// `grep_files` must refuse a tree whose entry names are not valid UTF-8,
/// naming the offending entry.
///
/// fff-search stores relative paths lossily, so each invalid byte becomes a
/// three-byte U+FFFD; `ChunkedString::read_to_buf` then truncates the inflated
/// path into a 4096-byte buffer and returns it through `from_utf8_unchecked`,
/// so the cut lands inside a replacement character. The `path` argument is
/// attacker-chosen, which is what makes this reachable. See UF-040 / #296.
///
/// Real directories, no mocks. Linux only in practice: APFS rejects non-UTF-8
/// entry names, so `create_dir` fails on macOS before the guard is reached.
#[tokio::test]
#[cfg(target_os = "linux")]
async fn grep_files_refuses_non_utf8_tree() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use terraphim_tools::ToolError;

    let tmp = tempfile::tempdir().expect("tempdir");

    // The six components contain 1500 invalid bytes, which expand to 4500
    // bytes under lossy storage and exceed the 4096-byte path buffer.
    let raw = vec![0xFFu8; 250];
    let segment = OsStr::from_bytes(&raw);
    let mut dir = tmp.path().to_path_buf();
    for _ in 0..6 {
        dir = dir.join(segment);
        std::fs::create_dir(&dir).expect("create nested directory");
    }
    std::fs::write(dir.join("payload.rs"), "fn needle() {}\n").expect("write payload");

    let config_state = minimal_config_state().await;
    let service = McpServer::builder(
        ToolRegistry::with_builtin_tools(),
        ToolContext::new().with_config_state(config_state),
    )
    .build();

    let err = service
        .call(
            "terraphim_grep",
            json!({"query": "needle", "path": tmp.path(), "limit": 10}),
        )
        .await
        .expect_err("grep_files over a hostile tree must fail");

    let message = match err {
        ToolError::InvalidParams(message) | ToolError::Internal(message) => message,
        other => panic!("unexpected tool error: {other}"),
    };
    assert!(
        message.contains("not valid UTF-8"),
        "error must say why the tree was refused, got: {message}"
    );
    assert!(
        message.contains("\\xff") || message.contains("\\xFF"),
        "error must name the offending entry's bytes, got: {message}"
    );
}
