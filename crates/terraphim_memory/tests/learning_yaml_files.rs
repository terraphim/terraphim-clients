//! Shared learnings are markdown files with YAML front matter. The YAML moved
//! from serde_yaml 0.9 to terraphim_yaml (terraphim-ai#3699); these tests use
//! real files to prove nothing changed for the files on disk:
//! - a learning file written by the serde_yaml 0.9.34 build reads back
//!   unchanged;
//! - a learning written by this build to a real file reads back unchanged,
//!   and its front matter keeps every YAML-ambiguous string a string.
#![cfg(feature = "shared-learning")]

#[path = "support/sample_learning.rs"]
mod sample_learning;

use std::path::{Path, PathBuf};

use terraphim_memory::shared_learning::types::SharedLearning;
use terraphim_memory::shared_learning::{MarkdownLearningStore, MarkdownStoreConfig};

fn store(dir: &Path) -> MarkdownLearningStore {
    MarkdownLearningStore::with_config(MarkdownStoreConfig {
        learnings_dir: dir.to_path_buf(),
        shared_dir_name: "shared".to_string(),
    })
}

/// Every field, for comparison (SharedLearning has no PartialEq).
fn fields(learning: &SharedLearning) -> serde_json::Value {
    serde_json::to_value(learning).expect("SharedLearning serialises")
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/learning-written-by-serde_yaml-0.9.34.md")
}

#[tokio::test]
async fn a_learning_file_written_by_serde_yaml_reads_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let loaded = store(dir.path()).load_from_path(&fixture()).await.unwrap();
    assert_eq!(fields(&loaded), fields(&sample_learning::learning()));
}

#[tokio::test]
async fn a_learning_saved_to_a_real_file_reads_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path());
    let learning = sample_learning::learning();
    store.save(&learning).await.unwrap();

    let path = dir
        .path()
        .join("yaml-fixture-agent/learning-yaml-fixture-0001.md");
    assert!(path.is_file(), "{} was not written", path.display());
    let loaded = store
        .load("yaml-fixture-agent", "learning-yaml-fixture-0001")
        .await
        .unwrap();
    assert_eq!(fields(&loaded), fields(&learning));

    // The front matter is YAML whose ambiguous words stay strings.
    let text = std::fs::read_to_string(&path).unwrap();
    let front = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("---\n"))
        .map(|(front, _)| front)
        .expect("front matter");
    let yaml: terraphim_yaml::Value = terraphim_yaml::from_str(front).unwrap();
    let keywords: Vec<&str> = yaml["keywords"]
        .as_sequence()
        .expect("keywords")
        .iter()
        .map(|k| k.as_str().expect("every keyword is a string"))
        .collect();
    assert_eq!(keywords, learning.keywords);
    assert_eq!(yaml["title"].as_str(), Some(learning.title.as_str()));
    assert_eq!(
        yaml["error_context"].as_str(),
        learning.error_context.as_deref()
    );
    assert_eq!(yaml["quality"]["success_rate"].as_f64(), Some(0.75));
}

#[tokio::test]
async fn the_serde_yaml_file_saved_again_reads_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path());
    let from_serde_yaml = store.load_from_path(&fixture()).await.unwrap();
    store.save(&from_serde_yaml).await.unwrap();
    let again = store
        .load("yaml-fixture-agent", "learning-yaml-fixture-0001")
        .await
        .unwrap();
    assert_eq!(fields(&again), fields(&from_serde_yaml));
}
