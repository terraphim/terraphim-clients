//! TSA-based session connectors
//!
//! These connectors wrap terraphim-session-analyzer's connectors
//! to provide enhanced parsing capabilities.

use super::from_normalized_session;
use crate::connector::{ConnectorStatus, ImportOptions, ImportRecord, SessionConnector};
use crate::model::Session;
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::PathBuf;
use terraphim_session_analyzer::connectors::{
    ImportOptions as ClaImportOptions, SessionConnector as ClaSessionConnector,
};

/// TSA-powered Claude Code connector
///
/// Uses terraphim-session-analyzer for enhanced parsing with agent attribution,
/// tool tracking, and detailed analytics.
#[derive(Debug, Default)]
pub struct ClaClaudeConnector {
    inner: terraphim_session_analyzer::connectors::ClaudeCodeConnector,
}

#[async_trait]
impl SessionConnector for ClaClaudeConnector {
    fn source_id(&self) -> &str {
        "claude-code"
    }

    fn display_name(&self) -> &str {
        "Claude Code (CLA)"
    }

    fn detect(&self) -> ConnectorStatus {
        match self.inner.detect() {
            terraphim_session_analyzer::connectors::ConnectorStatus::Available {
                path,
                sessions_estimate,
            } => ConnectorStatus::Available {
                path,
                sessions_estimate,
            },
            terraphim_session_analyzer::connectors::ConnectorStatus::NotFound => {
                ConnectorStatus::NotFound
            }
            terraphim_session_analyzer::connectors::ConnectorStatus::Error(e) => {
                ConnectorStatus::Error(e)
            }
        }
    }

    fn default_path(&self) -> Option<PathBuf> {
        self.inner.default_path()
    }

    async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        self.import_recording(options, &mut ImportRecord::default())
            .await
    }

    async fn import_recording(
        &self,
        options: &ImportOptions,
        record: &mut ImportRecord,
    ) -> Result<Vec<Session>> {
        let cla_options = to_cla_options(options);
        let import_path = cla_options.path.clone().or_else(|| self.default_path());

        // CLA import is synchronous, wrap in blocking task
        // Create a new connector inside the blocking task since it's stateless
        let mut sessions = tokio::task::spawn_blocking(move || {
            let connector = terraphim_session_analyzer::connectors::ClaudeCodeConnector;
            connector.import(&cla_options)
        })
        .await??;

        if let Some(path) = import_path {
            let source_paths = index_claude_transcripts(&path);
            for session in &mut sessions {
                if let Some(source_path) = source_paths.get(&session.external_id) {
                    session.source_path.clone_from(source_path);
                }
            }
            report_unimported_transcripts(&path, &sessions, record);
        }

        Ok(sessions
            .into_iter()
            .map(|ns| from_normalized_session(ns, "cla"))
            .collect())
    }
}

/// Surface transcripts the TSA import could not consume.
///
/// `SessionParser::from_directory` logs per-file parse failures internally and
/// returns only the parsers that produced sessions, so this replays the same
/// walk (`.jsonl` at depth <= 2) and re-parses just the files no imported
/// session can be traced back to. A file that re-parses cleanly was consumed
/// under a session id different from its filename (for example a renamed
/// transcript); only a real parse failure is reported as skipped.
fn report_unimported_transcripts(
    import_path: &std::path::Path,
    sessions: &[terraphim_session_analyzer::connectors::NormalizedSession],
    record: &mut ImportRecord,
) {
    use terraphim_session_analyzer::parser::SessionParser;

    let imported_ids: std::collections::HashSet<&str> = sessions
        .iter()
        .map(|session| session.external_id.as_str())
        .collect();

    let mut transcript_paths = |path: &std::path::Path| -> Vec<PathBuf> {
        if path.is_file() {
            return vec![path.to_path_buf()];
        }
        let mut transcripts = Vec::new();
        for entry in walkdir::WalkDir::new(path).max_depth(2).into_iter() {
            match entry {
                Ok(entry) => {
                    if entry
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == "jsonl")
                    {
                        transcripts.push(entry.into_path());
                    }
                }
                Err(error) => {
                    if let Some(path) = error.path() {
                        record.report_skipped_source(path.to_path_buf());
                    }
                    tracing::debug!("Failed to walk {}: {error}", import_path.display());
                }
            }
        }
        transcripts
    };

    let mut skipped = 0_usize;
    for transcript in transcript_paths(import_path) {
        let accounted = transcript
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| imported_ids.contains(stem));
        if accounted {
            continue;
        }
        match SessionParser::from_file(&transcript) {
            // Parsed cleanly: the transcript was consumed under a session id
            // that differs from its filename (a renamed copy) or yielded no
            // entries — either way the file was read.
            Ok(_) => {}
            Err(_) => {
                skipped += 1;
                record.report_skipped_source(transcript);
            }
        }
    }
    if skipped > 0 {
        tracing::warn!("Skipped {skipped} unreadable Claude session file(s)");
    }
}

fn index_claude_transcripts(import_path: &std::path::Path) -> HashMap<String, PathBuf> {
    if import_path.is_file() {
        return import_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .zip(std::fs::canonicalize(import_path).ok())
            .map(|(stem, path)| HashMap::from([(stem.to_string(), path)]))
            .unwrap_or_default();
    }

    walkdir::WalkDir::new(import_path)
        .max_depth(3)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.into_path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .filter_map(|path| {
            let stem = path.file_stem()?.to_str()?.to_string();
            let canonical_path = std::fs::canonicalize(path).ok()?;
            Some((stem, canonical_path))
        })
        .collect()
}

/// CLA-powered Cursor IDE connector
///
/// Uses claude-log-analyzer's Cursor connector for SQLite parsing.
#[cfg(feature = "tsa-full")]
#[derive(Debug, Default)]
pub struct ClaCursorConnector {
    inner: terraphim_session_analyzer::connectors::cursor::CursorConnector,
}

#[cfg(feature = "tsa-full")]
#[async_trait]
impl SessionConnector for ClaCursorConnector {
    fn source_id(&self) -> &str {
        "cursor"
    }

    fn display_name(&self) -> &str {
        "Cursor IDE"
    }

    fn detect(&self) -> ConnectorStatus {
        match self.inner.detect() {
            terraphim_session_analyzer::connectors::ConnectorStatus::Available {
                path,
                sessions_estimate,
            } => ConnectorStatus::Available {
                path,
                sessions_estimate,
            },
            terraphim_session_analyzer::connectors::ConnectorStatus::NotFound => {
                ConnectorStatus::NotFound
            }
            terraphim_session_analyzer::connectors::ConnectorStatus::Error(e) => {
                ConnectorStatus::Error(e)
            }
        }
    }

    fn default_path(&self) -> Option<PathBuf> {
        self.inner.default_path()
    }

    async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        let cla_options = to_cla_options(options);

        // CLA import is synchronous, wrap in blocking task
        // Create a new connector inside the blocking task since it's stateless
        let sessions = tokio::task::spawn_blocking(move || {
            let connector = terraphim_session_analyzer::connectors::cursor::CursorConnector;
            connector.import(&cla_options)
        })
        .await??;

        Ok(sessions
            .into_iter()
            .map(|ns| from_normalized_session(ns, "cursor"))
            .collect())
    }
}

/// Convert our ImportOptions to CLA's ImportOptions
fn to_cla_options(options: &ImportOptions) -> ClaImportOptions {
    ClaImportOptions {
        path: options.path.clone(),
        since: options.since,
        until: options.until,
        limit: options.limit,
        incremental: options.incremental,
    }
}

// Placeholder for when tsa-full is not enabled
#[cfg(not(feature = "tsa-full"))]
#[derive(Debug, Default)]
pub struct ClaCursorConnector;

#[cfg(not(feature = "tsa-full"))]
#[async_trait]
impl SessionConnector for ClaCursorConnector {
    fn source_id(&self) -> &str {
        "cursor-stub"
    }

    fn display_name(&self) -> &str {
        "Cursor IDE (requires tsa-full feature)"
    }

    fn detect(&self) -> ConnectorStatus {
        ConnectorStatus::Error("Cursor support requires tsa-full feature".to_string())
    }

    fn default_path(&self) -> Option<PathBuf> {
        None
    }

    async fn import(&self, _options: &ImportOptions) -> Result<Vec<Session>> {
        anyhow::bail!("Cursor support requires tsa-full feature")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cla_claude_connector() {
        let connector = ClaClaudeConnector::default();
        assert_eq!(connector.source_id(), "claude-code");
        assert_eq!(connector.display_name(), "Claude Code (CLA)");
    }

    #[cfg(feature = "tsa-full")]
    #[test]
    fn test_cla_cursor_connector() {
        let connector = ClaCursorConnector::default();
        assert_eq!(connector.source_id(), "cursor");
        assert_eq!(connector.display_name(), "Cursor IDE");
    }
}
