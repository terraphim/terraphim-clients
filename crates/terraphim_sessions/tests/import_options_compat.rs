//! The import API must stay source compatible with the published 3.1.2.
//!
//! These tests live outside the crate on purpose: only an external crate sees
//! `#[non_exhaustive]`, private fields and missing trait methods the way a
//! third-party connector does.

use anyhow::Result;
use async_trait::async_trait;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use terraphim_sessions::ConnectorRegistry;
use terraphim_sessions::connector::NativeClaudeConnector;
use terraphim_sessions::{ConnectorStatus, ImportOptions, ImportRecord, Session, SessionConnector};

const TRANSCRIPT: &str = r#"{"type":"user","uuid":"u1","sessionId":"good","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"synthetic fixture"}}"#;

/// Every 3.1.2 field and nothing else. Do not add `..Default::default()`: a
/// new, private or non-exhaustive field must fail to compile here.
#[test]
fn import_options_has_exactly_the_published_fields() {
    let options = ImportOptions {
        path: Some(PathBuf::from("/synthetic")),
        since: None,
        until: None,
        limit: Some(3),
        incremental: true,
    };
    let ImportOptions {
        path,
        since,
        until,
        limit,
        incremental,
    } = options;

    assert_eq!(path, Some(PathBuf::from("/synthetic")));
    assert_eq!((since, until), (None, None));
    assert_eq!(limit, Some(3));
    assert!(incremental);
}

/// Implements only the methods that 3.1.2 required.
struct PublishedApiConnector {
    root: PathBuf,
}

#[async_trait]
impl SessionConnector for PublishedApiConnector {
    fn source_id(&self) -> &str {
        "published-api"
    }

    fn display_name(&self) -> &str {
        "Published API"
    }

    fn detect(&self) -> ConnectorStatus {
        ConnectorStatus::Available {
            path: self.root.clone(),
            sessions_estimate: None,
        }
    }

    fn default_path(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }

    async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        let options = options.clone().with_path(self.root.clone());
        NativeClaudeConnector.import(&options).await
    }
}

#[tokio::test]
async fn connector_with_only_the_published_methods_still_imports() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("good.jsonl"), TRANSCRIPT).unwrap();
    let connector: Box<dyn SessionConnector> = Box::new(PublishedApiConnector {
        root: dir.path().to_path_buf(),
    });
    let mut record = ImportRecord::default();

    let sessions = connector
        .import_recording(&ImportOptions::new(), &mut record)
        .await
        .unwrap();

    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].external_id, "good");
    assert!(record.skipped_sources().is_empty());
    assert!(!record.had_transient_failure());
}

#[test]
fn appending_a_record_keeps_order_and_the_transient_failure() {
    let mut record = ImportRecord::default();
    record.report_skipped_source("first");
    record.report_transient_failure();
    let mut other = ImportRecord::default();
    other.report_skipped_source("second");

    record.append(other);

    assert_eq!(
        record.skipped_sources(),
        [PathBuf::from("first"), PathBuf::from("second")]
    );
    assert!(record.had_transient_failure());

    let mut outer = ImportRecord::default();
    outer.append(record);
    assert!(outer.had_transient_failure());
}

/// One unreadable source for every connector that records skipped sources.
///
/// The transcript is a dangling link because the analyser behind `claude-code`
/// tolerates undecodable lines and only rejects a file it cannot open.
#[cfg(unix)]
fn write_unreadable_sources(root: &Path) -> Vec<(&'static str, PathBuf)> {
    let transcript = root.join("broken.jsonl");
    let history = root.join(".aider.chat.history.md");
    let cursor = root.join("state.vscdb");
    let kilo = root.join("kilo.db");
    let conversation = root.join("tasks/t1/api_conversation_history.json");
    std::fs::create_dir_all(root.join("state")).unwrap();
    std::fs::create_dir_all(root.join("tasks/t1")).unwrap();
    std::fs::write(
        root.join("state/taskHistory.json"),
        r#"[{"id":"t1","ts":1750000000000,"task":"synthetic"}]"#,
    )
    .unwrap();
    for path in [&history, &cursor, &kilo, &conversation] {
        std::fs::write(path, [0xff, 0xfe, 0xfd]).unwrap();
    }
    std::os::unix::fs::symlink(root.join("absent"), &transcript).unwrap();
    vec![
        ("claude-code-native", transcript.clone()),
        ("claude-code", transcript.clone()),
        ("codex", transcript),
        ("aider", history),
        ("cursor", cursor),
        ("kilo", kilo),
        ("cline", conversation),
    ]
}

#[cfg(unix)]
#[tokio::test]
async fn every_recording_connector_adds_its_unreadable_source() {
    let dir = tempfile::tempdir().unwrap();
    let options = ImportOptions::new().with_path(dir.path().to_path_buf());
    let registry = ConnectorRegistry::new();

    for (source_id, unreadable) in write_unreadable_sources(dir.path()) {
        // Connectors behind a disabled feature are not registered.
        let Some(connector) = registry.get(source_id) else {
            continue;
        };
        let mut record = ImportRecord::default();
        record.report_skipped_source("earlier");

        let recorded = connector
            .import_recording(&options, &mut record)
            .await
            .unwrap();
        let plain = connector.import(&options).await.unwrap();

        assert_eq!(
            record.skipped_sources(),
            [PathBuf::from("earlier"), unreadable],
            "{source_id}"
        );
        assert!(!record.had_transient_failure(), "{source_id}");
        assert_eq!(recorded.len(), plain.len(), "{source_id}");
    }
}
