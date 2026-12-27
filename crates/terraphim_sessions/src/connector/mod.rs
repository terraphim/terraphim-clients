//! Session Connectors for multi-source session management
//!
//! This module provides a unified interface for importing sessions
//! from various AI coding assistants.

mod native;

#[cfg(any(
    feature = "minimax-connector",
    feature = "devin-connector",
    feature = "grok-connector",
    feature = "nimbalyst-connector",
    feature = "kilo-connector",
    feature = "antigravity-connector"
))]
mod local_store;

#[cfg(feature = "minimax-connector")]
mod minimax;

#[cfg(feature = "devin-connector")]
mod devin;

#[cfg(feature = "grok-connector")]
mod grok;

#[cfg(feature = "nimbalyst-connector")]
mod nimbalyst;

#[cfg(feature = "kilo-connector")]
mod kilo;

#[cfg(feature = "antigravity-connector")]
mod antigravity;

#[cfg(feature = "aider-connector")]
mod aider;

#[cfg(feature = "cline-connector")]
mod cline;

#[cfg(feature = "opencode-connector")]
mod opencode;

#[cfg(feature = "codex-connector")]
mod codex;

#[cfg(feature = "cursor-connector")]
mod cursor;

pub use native::NativeClaudeConnector;

#[cfg(feature = "minimax-connector")]
pub use minimax::MinimaxConnector;

#[cfg(feature = "devin-connector")]
pub use devin::DevinConnector;

#[cfg(feature = "grok-connector")]
pub use grok::GrokConnector;

#[cfg(feature = "nimbalyst-connector")]
pub use nimbalyst::NimbalystConnector;

#[cfg(feature = "kilo-connector")]
pub use kilo::KiloConnector;

#[cfg(feature = "antigravity-connector")]
pub use antigravity::AntigravityConnector;

#[cfg(feature = "aider-connector")]
pub use aider::AiderConnector;

#[cfg(feature = "cline-connector")]
pub use cline::ClineConnector;

#[cfg(feature = "opencode-connector")]
pub use opencode::OpenCodeConnector;

#[cfg(feature = "codex-connector")]
pub use codex::CodexConnector;

#[cfg(feature = "cursor-connector")]
pub use cursor::CursorConnector;

use crate::model::Session;
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashSet;
use std::path::PathBuf;
use tokio::sync::mpsc;

/// Status of a connector's detection
#[derive(Debug, Clone)]
pub enum ConnectorStatus {
    /// Connector found with estimated session count
    Available {
        path: PathBuf,
        sessions_estimate: Option<usize>,
    },
    /// Connector's data directory not found
    NotFound,
    /// Connector found but has errors
    Error(String),
}

impl ConnectorStatus {
    /// Check if connector is available
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }
}

/// Options for importing sessions
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    /// Override the default path
    pub path: Option<PathBuf>,
    /// Only import sessions after this timestamp
    pub since: Option<jiff::Timestamp>,
    /// Only import sessions before this timestamp
    pub until: Option<jiff::Timestamp>,
    /// Maximum sessions to import
    pub limit: Option<usize>,
    /// Skip sessions already imported (for incremental updates)
    pub incremental: bool,
}

/// What an import could not read.
///
/// The caller owns the record and lends it to
/// [`SessionConnector::import_recording`]. One record can collect the results
/// of several connectors.
#[derive(Debug, Clone, Default)]
pub struct ImportRecord {
    skipped_sources: Vec<PathBuf>,
    transient_failure: bool,
}

impl ImportRecord {
    /// Record a source file or directory that could not be consumed.
    ///
    /// The persistent cache stores these paths with their metadata, so a later
    /// run retries them once they change or become readable.
    pub fn report_skipped_source(&mut self, path: impl Into<PathBuf>) {
        self.skipped_sources.push(path.into());
    }

    /// Record that a source could not be read for a transient reason, such as
    /// a locked database. The partial result must not be persisted.
    pub fn report_transient_failure(&mut self) {
        self.transient_failure = true;
    }

    /// Skipped source paths in the order connectors reported them.
    #[must_use]
    pub fn skipped_sources(&self) -> &[PathBuf] {
        &self.skipped_sources
    }

    /// Whether any source failed for a transient reason.
    #[must_use]
    pub fn had_transient_failure(&self) -> bool {
        self.transient_failure
    }

    /// Add everything from `other`, for a reader that has to fill its own
    /// record, for example on a blocking thread.
    pub fn append(&mut self, other: Self) {
        self.skipped_sources.extend(other.skipped_sources);
        self.transient_failure |= other.transient_failure;
    }
}

impl ImportOptions {
    /// Create new import options
    pub fn new() -> Self {
        Self::default()
    }

    /// Set path override
    pub fn with_path(mut self, path: PathBuf) -> Self {
        self.path = Some(path);
        self
    }

    /// Set limit
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Enable incremental mode
    pub fn incremental(mut self) -> Self {
        self.incremental = true;
        self
    }
}

/// Trait for session connectors
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait SessionConnector: Send + Sync {
    /// Unique identifier for this connector
    fn source_id(&self) -> &str;

    /// Human-readable name
    fn display_name(&self) -> &str;

    /// Check if this connector's data source is available
    fn detect(&self) -> ConnectorStatus;

    /// Get the default data path for this connector
    fn default_path(&self) -> Option<PathBuf>;

    /// Get every source root that contributes to this connector's import.
    ///
    /// Most connectors import a single default path. Connectors that merge
    /// several stores must override this so persistent-cache invalidation
    /// observes every store.
    fn fingerprint_paths(&self) -> Vec<PathBuf> {
        self.default_path().into_iter().collect()
    }

    /// Import sessions from this source
    async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>>;

    /// Import sessions and add the sources that could not be read to `record`.
    ///
    /// Aggregate imports call this method. The default calls
    /// [`import`](Self::import) and records nothing. Override it when the
    /// connector can skip a source, or when it calls other connectors: pass
    /// `record` on to their `import_recording`. An `import` that delegates to
    /// this method requires the override, or the two call each other forever.
    async fn import_recording(
        &self,
        options: &ImportOptions,
        _record: &mut ImportRecord,
    ) -> Result<Vec<Session>> {
        self.import(options).await
    }

    /// Check if this connector supports real-time watching
    fn supports_watch(&self) -> bool {
        false
    }

    /// Start watching for new sessions in real-time.
    ///
    /// Returns a receiver that emits sessions as they are detected.
    ///
    /// ## Deduplication contract
    ///
    /// Implementations MUST debounce rapid filesystem events and deduplicate emissions:
    /// - Multiple `Modify` events for the same file within a quiescent period (≤ 250 ms)
    ///   MUST result in at most one session emission per quiescent window.
    /// - A session is only emitted when its `messages.len()` has increased since the last
    ///   emission for that path (dedup key: `(path, messages.len)`).
    ///
    /// Callers may see a session emitted more than once if the file grows across separate
    /// quiescent windows, but MUST NOT see repeated emissions carrying identical content.
    ///
    /// Default implementation returns an error if not supported.
    async fn watch(&self) -> Result<mpsc::Receiver<Session>> {
        anyhow::bail!("Watch not supported for this connector")
    }
}

/// Registry of available connectors
pub struct ConnectorRegistry {
    connectors: Vec<Box<dyn SessionConnector>>,
}

impl ConnectorRegistry {
    /// Create a new registry with all available connectors
    #[must_use]
    #[allow(clippy::vec_init_then_push)] // Feature-gated conditional pushes prevent using vec![]
    pub fn new() -> Self {
        let mut connectors: Vec<Box<dyn SessionConnector>> = Vec::new();

        // Add native Claude Code connector (always available)
        connectors.push(Box::new(NativeClaudeConnector));

        // Add Aider connector if feature enabled
        #[cfg(feature = "aider-connector")]
        connectors.push(Box::new(AiderConnector));

        // Add Cline connector if feature enabled
        #[cfg(feature = "cline-connector")]
        connectors.push(Box::new(ClineConnector::new()));

        // Add OpenCode connector if feature enabled
        #[cfg(feature = "opencode-connector")]
        connectors.push(Box::new(OpenCodeConnector));

        // Add Codex connector if feature enabled
        #[cfg(feature = "codex-connector")]
        connectors.push(Box::new(CodexConnector));

        // Add Cursor connector if feature enabled
        #[cfg(feature = "cursor-connector")]
        connectors.push(Box::new(CursorConnector));

        #[cfg(feature = "minimax-connector")]
        connectors.push(Box::new(MinimaxConnector::default()));

        #[cfg(feature = "devin-connector")]
        connectors.push(Box::new(DevinConnector::default()));

        #[cfg(feature = "grok-connector")]
        connectors.push(Box::new(GrokConnector::default()));

        #[cfg(feature = "nimbalyst-connector")]
        connectors.push(Box::new(NimbalystConnector::default()));

        #[cfg(feature = "kilo-connector")]
        connectors.push(Box::new(KiloConnector::default()));

        #[cfg(feature = "antigravity-connector")]
        connectors.push(Box::new(AntigravityConnector::default()));

        // Keep both Claude connectors registered because their source IDs are
        // part of the public import contract. Aggregate imports prefer the
        // native representation when both connectors find the same file.
        #[cfg(feature = "terraphim-session-analyzer")]
        connectors.push(Box::new(crate::cla::ClaClaudeConnector::default()));

        // Prefer the dedicated Cursor connector when it is enabled, avoiding
        // two connectors with the same public source ID.
        #[cfg(all(feature = "tsa-full", not(feature = "cursor-connector")))]
        connectors.push(Box::new(crate::cla::ClaCursorConnector::default()));

        Self { connectors }
    }

    /// Get all registered connectors
    #[must_use]
    pub fn connectors(&self) -> &[Box<dyn SessionConnector>] {
        &self.connectors
    }

    #[cfg(all(test, any(feature = "kilo-connector", feature = "opencode-connector")))]
    pub(crate) fn with_connectors(connectors: Vec<Box<dyn SessionConnector>>) -> Self {
        Self { connectors }
    }

    /// Find a connector by source ID
    #[must_use]
    pub fn get(&self, source_id: &str) -> Option<&dyn SessionConnector> {
        self.connectors
            .iter()
            .find(|c| c.source_id() == source_id)
            .map(|c| c.as_ref())
    }

    /// Detect all available connectors
    pub fn detect_all(&self) -> Vec<(&str, ConnectorStatus)> {
        self.connectors
            .iter()
            .map(|c| (c.source_id(), c.detect()))
            .collect()
    }

    /// Get all available (detected) connectors
    pub fn available(&self) -> Vec<&dyn SessionConnector> {
        self.connectors
            .iter()
            .filter(|c| c.detect().is_available())
            .map(|c| c.as_ref())
            .collect()
    }

    /// Import sessions from all available connectors
    pub async fn import_all(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        Ok(self.import_all_with_status(options).await?.sessions)
    }

    pub(crate) async fn import_all_with_status(
        &self,
        options: &ImportOptions,
    ) -> Result<ImportAllResult> {
        let connectors: Vec<&dyn SessionConnector> = if options.path.is_some() {
            self.connectors
                .iter()
                .map(|connector| connector.as_ref())
                .collect()
        } else {
            self.available()
        };
        let total_connectors = connectors.len();
        // A global limit applies to the merged result, so no connector may
        // pre-truncate its own list: a session a later connector would yield
        // can still belong to the global newest N.
        let connector_options = ImportOptions {
            limit: None,
            ..options.clone()
        };
        let mut all_sessions = Vec::new();
        let mut native_claude_paths = HashSet::new();
        let mut native_claude_external_ids = HashSet::new();
        let mut failed_connectors = 0_usize;
        let mut record = ImportRecord::default();

        for (idx, connector) in connectors.iter().enumerate() {
            tracing::info!(
                "Importing from {}/{}: {}",
                idx + 1,
                total_connectors,
                connector.display_name()
            );

            match connector
                .import_recording(&connector_options, &mut record)
                .await
            {
                Ok(mut sessions) => {
                    deduplicate_claude_sessions(
                        &mut sessions,
                        &mut native_claude_paths,
                        &mut native_claude_external_ids,
                    );
                    let count = sessions.len();
                    all_sessions.append(&mut sessions);
                    tracing::info!(
                        "  Imported {} sessions from {}",
                        count,
                        connector.display_name()
                    );
                }
                Err(e) => {
                    failed_connectors += 1;
                    tracing::warn!("Failed to import from {}: {}", connector.display_name(), e);
                }
            }
        }

        // With a limit the result is the newest `limit` sessions across every
        // selected connector, not the first `limit` in registry order. Same
        // recency key as local_store::select_and_redact: `started_at`
        // descending with `None` last, then `id` ascending.
        if let Some(limit) = options.limit {
            all_sessions.sort_by(|a, b| {
                b.started_at
                    .cmp(&a.started_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            all_sessions.truncate(limit);
            tracing::info!("Reached global limit of {} sessions", limit);
        }

        tracing::info!("Total sessions imported: {}", all_sessions.len());
        Ok(ImportAllResult {
            sessions: all_sessions,
            failed_connectors,
            record,
        })
    }

    /// Start watching all connectors that support watching
    ///
    /// Returns a vector of receivers that emit sessions as they are detected.
    pub async fn watch_all(&self) -> Vec<mpsc::Receiver<Session>> {
        let mut receivers = Vec::new();

        for connector in self.connectors() {
            if connector.supports_watch() {
                match connector.watch().await {
                    Ok(rx) => {
                        tracing::info!("Watching: {}", connector.display_name());
                        receivers.push(rx);
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Failed to start watch for {}: {}",
                            connector.display_name(),
                            e
                        );
                    }
                }
            }
        }

        receivers
    }
}

pub(crate) struct ImportAllResult {
    pub(crate) sessions: Vec<Session>,
    /// Connectors whose import failed outright; their outcomes are
    /// transient (locked databases, missing stores) and must never be
    /// persisted as a cache entry.
    pub(crate) failed_connectors: usize,
    /// Sources the connectors could not read.
    pub(crate) record: ImportRecord,
}

fn deduplicate_claude_sessions(
    sessions: &mut Vec<Session>,
    native_claude_paths: &mut HashSet<PathBuf>,
    native_claude_external_ids: &mut HashSet<String>,
) {
    sessions.retain(|session| match session.source.as_str() {
        "claude-code-native" => {
            native_claude_paths.insert(canonical_source_path(&session.source_path));
            native_claude_external_ids.insert(session.external_id.clone());
            true
        }
        "claude-code" => {
            !native_claude_paths.contains(&canonical_source_path(&session.source_path))
                && !native_claude_external_ids.contains(&session.external_id)
        }
        _ => true,
    });
}

fn canonical_source_path(path: &std::path::Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

impl Default for ConnectorRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Reopen a selected transcript for ATIF's reasoning-aware projection.
/// The standard connector import retains the previously published record layout.
pub async fn import_trajectory(session: &crate::Session) -> anyhow::Result<crate::Session> {
    let path = &session.source_path;
    let imported = match session.source.as_str() {
        "claude-code-native" => {
            NativeClaudeConnector
                .parse_with_reasoning(path, true)
                .await?
        }
        #[cfg(feature = "codex-connector")]
        "codex" => CodexConnector.parse_with_reasoning(path, true).await?,
        _ => anyhow::bail!("unsupported trajectory source"),
    };
    let mut imported = imported
        .filter(|item| item.id == session.id)
        .ok_or_else(|| anyhow::anyhow!("selected trajectory source changed"))?;
    crate::redaction::redact_sessions(std::slice::from_mut(&mut imported));
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "terraphim-session-analyzer")]
    use crate::search_tests_support::write_claude_jsonl;

    #[test]
    fn test_connector_registry_creation() {
        let registry = ConnectorRegistry::new();
        assert!(!registry.connectors().is_empty());
    }

    #[test]
    fn connector_source_ids_are_unique() {
        let registry = ConnectorRegistry::new();
        let mut source_ids = std::collections::HashSet::new();

        for connector in registry.connectors() {
            assert!(
                source_ids.insert(connector.source_id()),
                "duplicate connector source ID: {}",
                connector.source_id()
            );
        }
    }

    #[cfg(feature = "terraphim-session-analyzer")]
    #[test]
    fn native_claude_connector_precedes_claude_analyser_connector() {
        let registry = ConnectorRegistry::new();
        let source_ids: Vec<_> = registry
            .connectors
            .iter()
            .map(|connector| connector.source_id())
            .collect();
        let native_position = source_ids
            .iter()
            .position(|source_id| *source_id == "claude-code-native")
            .expect("native Claude connector is registered");
        let analyser_position = source_ids
            .iter()
            .position(|source_id| *source_id == "claude-code")
            .expect("Claude analyser connector is registered");

        assert!(native_position < analyser_position);
    }

    #[cfg(feature = "terraphim-session-analyzer")]
    #[tokio::test]
    async fn aggregate_import_deduplicates_claude_transcript_by_canonical_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_claude_jsonl(
            tmp.path(),
            "shared.jsonl",
            &[
                serde_json::json!({
                    "uuid": "user-1",
                    "parentUuid": null,
                    "sessionId": "shared",
                    "timestamp": "2026-12-23T12:00:00Z",
                    "userType": "external",
                    "type": "user",
                    "cwd": "/project",
                    "message": { "role": "user", "content": "hello" }
                }),
                serde_json::json!({
                    "uuid": "assistant-1",
                    "parentUuid": "user-1",
                    "sessionId": "shared",
                    "timestamp": "2026-12-23T12:00:01Z",
                    "userType": "external",
                    "type": "assistant",
                    "cwd": "/project",
                    "message": {
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "hello back" }]
                    }
                }),
            ],
        );
        let options = ImportOptions::new().with_path(tmp.path().to_path_buf());
        let mut native = NativeClaudeConnector
            .import(&options)
            .await
            .expect("native import");
        let service = crate::SessionService::new();
        let mut cla = service
            .import_from("claude-code", &options)
            .await
            .expect("explicit CLA import");
        assert_eq!(native.len(), 1);
        assert_eq!(cla.len(), 1);

        let mut native_paths = HashSet::new();
        let mut native_external_ids = HashSet::new();
        deduplicate_claude_sessions(&mut native, &mut native_paths, &mut native_external_ids);
        deduplicate_claude_sessions(&mut cla, &mut native_paths, &mut native_external_ids);
        native.extend(cla);

        assert_eq!(native.len(), 1);
        assert_eq!(native[0].source, "claude-code-native");

        let registry = ConnectorRegistry::new();
        let source_ids: Vec<_> = registry
            .connectors()
            .iter()
            .map(|connector| connector.source_id())
            .collect();
        assert!(source_ids.contains(&"claude-code-native"));
        assert!(source_ids.contains(&"claude-code"));
    }

    #[cfg(feature = "terraphim-session-analyzer")]
    #[tokio::test]
    async fn aggregate_import_deduplicates_renamed_claude_transcript_by_external_id() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_claude_jsonl(
            tmp.path(),
            "renamed-copy.jsonl",
            &[
                serde_json::json!({
                    "uuid": "user-1",
                    "parentUuid": null,
                    "sessionId": "original-session-id",
                    "timestamp": "2026-12-23T12:00:00Z",
                    "userType": "external",
                    "type": "user",
                    "cwd": "/project",
                    "message": { "role": "user", "content": "hello" }
                }),
                serde_json::json!({
                    "uuid": "assistant-1",
                    "parentUuid": "user-1",
                    "sessionId": "original-session-id",
                    "timestamp": "2026-12-23T12:00:01Z",
                    "userType": "external",
                    "type": "assistant",
                    "cwd": "/project",
                    "message": {
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "hello back" }]
                    }
                }),
            ],
        );

        let registry = ConnectorRegistry {
            connectors: vec![
                Box::new(NativeClaudeConnector),
                Box::new(crate::cla::ClaClaudeConnector::default()),
            ],
        };
        let sessions = registry
            .import_all(&ImportOptions::new().with_path(tmp.path().to_path_buf()))
            .await
            .expect("aggregate import");

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].source, "claude-code-native");
        assert_eq!(sessions[0].external_id, "original-session-id");
    }

    /// A test-only registry of real connectors pointed at synthetic stores:
    /// the earlier-registered connector holds `limit` older sessions and the
    /// later-registered connector holds a newer one.
    #[cfg(all(feature = "devin-connector", feature = "terraphim-session-analyzer"))]
    #[tokio::test]
    async fn import_all_limit_returns_the_globally_newest_sessions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for name in ["older-a", "older-b"] {
            write_claude_jsonl(
                tmp.path(),
                &format!("{name}.jsonl"),
                &[serde_json::json!({
                    "uuid": format!("{name}-u1"),
                    "sessionId": name,
                    "timestamp": "2024-01-01T00:00:00Z",
                    "type": "user",
                    "cwd": "/project",
                    "message": { "role": "user", "content": "old" }
                })],
            );
        }
        let database = tmp.path().join("sessions.db");
        let db = rusqlite::Connection::open(&database).unwrap();
        db.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_directory TEXT,
                backend_type TEXT, model TEXT, agent_mode TEXT, created_at INTEGER,
                last_activity_at INTEGER, title TEXT, hidden INTEGER);
             CREATE TABLE message_nodes (row_id INTEGER PRIMARY KEY, session_id TEXT,
                node_id INTEGER, parent_node_id INTEGER, chat_message TEXT,
                created_at INTEGER, metadata TEXT);
             INSERT INTO sessions VALUES
                ('s1','/work','b','model-x','normal',1750000000,1750000000,'Newer',0);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO message_nodes (session_id, chat_message, created_at)
             VALUES ('s1', ?1, 1750000000)",
            [serde_json::json!({"message_id":"m1","role":"user","content":"newer"}).to_string()],
        )
        .unwrap();
        drop(db);

        let registry = ConnectorRegistry {
            connectors: vec![
                Box::new(NativeClaudeConnector),
                Box::new(DevinConnector::with_path(&database)),
            ],
        };
        let options = ImportOptions::new()
            .with_path(tmp.path().to_path_buf())
            .with_limit(2);
        let sessions = registry
            .import_all(&options)
            .await
            .expect("aggregate import");

        // Registry order alone would yield only the two older Claude
        // sessions; the merged recency sort must surface the newer Devin
        // session first.
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "devin:s1");
        assert_eq!(sessions[0].source, "devin");
        assert!(sessions.iter().any(|s| s.source == "claude-code-native"));
    }

    /// Imports `first` and then `second` with the native Claude connector.
    struct ParentConnector {
        first: PathBuf,
        second: PathBuf,
    }

    #[async_trait]
    impl SessionConnector for ParentConnector {
        fn source_id(&self) -> &str {
            "parent"
        }

        fn display_name(&self) -> &str {
            "Parent"
        }

        fn detect(&self) -> ConnectorStatus {
            ConnectorStatus::Available {
                path: self.first.clone(),
                sessions_estimate: None,
            }
        }

        fn default_path(&self) -> Option<PathBuf> {
            Some(self.first.clone())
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
            let mut sessions = Vec::new();
            for root in [&self.first, &self.second] {
                let options = options.clone().with_path(root.clone());
                sessions.extend(
                    NativeClaudeConnector
                        .import_recording(&options, record)
                        .await?,
                );
            }
            Ok(sessions)
        }
    }

    #[tokio::test]
    async fn parent_connector_keeps_the_records_of_its_children_in_the_cache() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let roots = ["first", "second"].map(|name| tmp.path().join(name));
        let broken = roots.each_ref().map(|root| root.join("broken.jsonl"));
        for path in &broken {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create root");
            std::fs::write(path, [0xff, 0xfe]).expect("write broken transcript");
        }
        let [first, second] = roots;
        let cache = tmp.path().join("cache/sessions.json");
        let service = crate::SessionService::with_registry(ConnectorRegistry {
            connectors: vec![Box::new(ParentConnector { first, second })],
        });

        service
            .load_or_import_persistent(&cache, crate::SessionCachePolicy::default())
            .await
            .expect("persistent import");

        let envelope: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cache).expect("read cache"))
                .expect("parse cache");
        let skipped: Vec<_> = envelope["skipped_sources"]
            .as_array()
            .expect("skipped sources")
            .iter()
            .map(|source| source["path"].as_str().map(PathBuf::from))
            .collect();
        assert_eq!(skipped, broken.map(Some));
    }

    #[test]
    fn test_import_options_builder() {
        let options = ImportOptions::new()
            .with_path(PathBuf::from("/test"))
            .with_limit(10)
            .incremental();

        assert_eq!(options.path, Some(PathBuf::from("/test")));
        assert_eq!(options.limit, Some(10));
        assert!(options.incremental);
    }
}
