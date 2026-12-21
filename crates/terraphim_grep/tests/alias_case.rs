//! Real CLI/file regression for #554: a thesaurus may only widen recall for an
//! exact-term query. The literal query keeps its own hits and aliases match
//! regardless of letter case, whatever the case of the canonical `nterm`.
#![cfg(feature = "code-search")]

use std::path::Path;
use std::process::Command;

fn write_two_file_corpus(root: &Path) -> std::path::PathBuf {
    let corpus = root.join("hay");
    std::fs::create_dir(&corpus).unwrap();
    std::fs::write(
        corpus.join("upper.md"),
        "# Notes\n\nWe chose SYSE.24 for this.\n",
    )
    .unwrap();
    std::fs::write(
        corpus.join("lower.md"),
        "# Notes\n\nwe chose syse.24 for this.\n",
    )
    .unwrap();
    corpus
}

fn sources(query: &str, thesaurus: Option<&Path>, corpus: &Path) -> Vec<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_terraphim-grep"));
    command.args([query, "--search-only", "--json", "-n", "10"]);
    if let Some(thesaurus) = thesaurus {
        command.arg("--thesaurus").arg(thesaurus);
    }
    let output = command.arg("--paths").arg(corpus).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut sources: Vec<String> = result["chunks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chunk| chunk["source"].as_str().unwrap().to_string())
        .collect();
    sources.sort();
    sources.dedup();
    sources
}

fn thesaurus_with_nterm(root: &Path, nterm: &str) -> std::path::PathBuf {
    let graph = root.join(format!("thesaurus-{}.json", nterm.len()));
    let body = serde_json::json!({
        "name": "repro",
        "data": {"syse.24": {"id": 1, "nterm": nterm, "url": "x.md"}}
    });
    std::fs::write(&graph, serde_json::to_vec(&body).unwrap()).unwrap();
    graph
}

#[test]
fn exact_term_query_with_mixed_case_nterm_returns_both_cases() {
    let root = tempfile::tempdir().unwrap();
    let corpus = write_two_file_corpus(root.path());
    let graph = thesaurus_with_nterm(root.path(), "SYSE.24 Example");
    assert_eq!(
        sources("SYSE.24", Some(&graph), &corpus),
        ["lower.md", "upper.md"]
    );
}

#[test]
fn exact_term_query_returns_both_cases_for_lower_and_query_equal_nterms() {
    let root = tempfile::tempdir().unwrap();
    let corpus = write_two_file_corpus(root.path());
    for nterm in ["syse.24 example", "SYSE.24"] {
        let graph = thesaurus_with_nterm(root.path(), nterm);
        assert_eq!(
            sources("SYSE.24", Some(&graph), &corpus),
            ["lower.md", "upper.md"],
            "nterm {nterm:?}"
        );
    }
}

#[test]
fn alias_found_in_a_case_differing_from_key_and_nterm() {
    let root = tempfile::tempdir().unwrap();
    let corpus = root.path().join("hay");
    std::fs::create_dir(&corpus).unwrap();
    std::fs::write(
        corpus.join("design.md"),
        "# Design\n\nThe Control Architecture is fixed early.\n",
    )
    .unwrap();
    let graph = root.path().join("thesaurus.json");
    std::fs::write(
        &graph,
        r#"{"name":"cad","data":{"cad.4":{"id":4,"nterm":"CAD.4 Co-design"},"control architecture":{"id":4,"nterm":"CAD.4 Co-design"}}}"#,
    )
    .unwrap();
    assert_eq!(sources("CAD.4", Some(&graph), &corpus), ["design.md"]);
}

#[test]
fn plain_query_without_thesaurus_keeps_smart_case() {
    let root = tempfile::tempdir().unwrap();
    let corpus = write_two_file_corpus(root.path());
    assert_eq!(sources("SYSE.24", None, &corpus), ["upper.md"]);
    assert_eq!(sources("syse.24", None, &corpus), ["lower.md", "upper.md"]);
}

#[test]
fn single_file_path_keeps_literal_hits_for_an_exact_term_query() {
    let root = tempfile::tempdir().unwrap();
    let corpus = write_two_file_corpus(root.path());
    let graph = thesaurus_with_nterm(root.path(), "SYSE.24 Example");
    assert_eq!(
        sources("SYSE.24", Some(&graph), &corpus.join("upper.md")),
        ["upper.md"]
    );
}

/// `lower.md` and `upper.md` hold `school` in two ASCII cases; `ecole.md`
/// holds only the non-ASCII capitalised alias `École`.
fn write_school_corpus(root: &Path) -> std::path::PathBuf {
    let corpus = root.join("hay");
    std::fs::create_dir(&corpus).unwrap();
    std::fs::write(corpus.join("lower.md"), "the school is here\n").unwrap();
    std::fs::write(corpus.join("upper.md"), "THE SCHOOL IS HERE\n").unwrap();
    std::fs::write(corpus.join("ecole.md"), "L'École est ici\n").unwrap();
    corpus
}

/// Aliases `school` and `école` with the canonical term `École`, so the set
/// mixes ASCII-foldable patterns with a non-ASCII capital.
fn school_thesaurus(root: &Path) -> std::path::PathBuf {
    let graph = root.join("school-thesaurus.json");
    let body = serde_json::json!({
        "name": "school",
        "data": {
            "school": {"id": 1, "nterm": "École", "url": "x.md"},
            "école": {"id": 1, "nterm": "École", "url": "x.md"}
        }
    });
    std::fs::write(&graph, serde_json::to_vec(&body).unwrap()).unwrap();
    graph
}

#[test]
fn non_ascii_capital_alias_does_not_make_the_literal_query_case_sensitive() {
    let root = tempfile::tempdir().unwrap();
    let corpus = write_school_corpus(root.path());
    let graph = school_thesaurus(root.path());
    assert_eq!(
        sources("school", Some(&graph), &corpus),
        ["ecole.md", "lower.md", "upper.md"]
    );
}

#[test]
fn single_file_path_groups_patterns_for_a_mixed_alias_set() {
    let root = tempfile::tempdir().unwrap();
    let corpus = write_school_corpus(root.path());
    let graph = school_thesaurus(root.path());
    for file in ["upper.md", "lower.md", "ecole.md"] {
        assert_eq!(
            sources("school", Some(&graph), &corpus.join(file)),
            [file],
            "single file {file}"
        );
    }
}

#[test]
fn thesaurus_results_are_a_superset_of_plain_results_for_mixed_aliases() {
    let root = tempfile::tempdir().unwrap();
    let corpus = write_school_corpus(root.path());
    let graph = school_thesaurus(root.path());
    // Only queries with plain hits: the CLI exits non-zero on an empty result.
    for query in ["school", "SCHOOL", "École"] {
        let plain = sources(query, None, &corpus);
        let widened = sources(query, Some(&graph), &corpus);
        assert!(!plain.is_empty(), "query {query:?} finds nothing plain");
        assert!(
            plain.iter().all(|source| widened.contains(source)),
            "query {query:?}: plain {plain:?} not within thesaurus {widened:?}"
        );
    }
}
