//! Kilo session connector: the Kilo CLI and desktop database, and the task
//! directories of the Kilo Code editor extension.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;

use super::local_store::{self, Draft};
use super::{ConnectorStatus, ImportOptions, ImportRecord, SessionConnector};
use crate::model::{ContentBlock, MessageRole, Session};

const SOURCE: &str = "kilo";

const EXTENSION: &str = "User/globalStorage/kilocode.kilo-code";

/// Kilo connector.
#[derive(Debug, Default)]
pub struct KiloConnector {
    paths: Vec<PathBuf>,
}

impl KiloConnector {
    /// Read from these databases or extension storage directories instead of
    /// the default locations.
    #[must_use]
    pub fn with_paths(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            paths: paths.into_iter().collect(),
        }
    }

    /// The database comes first, so it wins over a task with the same ID.
    fn locations(&self) -> Vec<PathBuf> {
        if !self.paths.is_empty() {
            return self.paths.clone();
        }
        let data_homes = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .into_iter()
            .chain(dirs::home_dir().map(|home| home.join(".local/share")));
        let editors = dirs::config_dir().into_iter().flat_map(|config| {
            ["Code", "Cursor"].map(|editor| config.join(editor).join(EXTENSION))
        });
        data_homes
            .map(|base| base.join("kilo/kilo.db"))
            .chain(editors)
            .filter(|path| path.exists())
            .collect()
    }
}

#[async_trait]
impl SessionConnector for KiloConnector {
    fn source_id(&self) -> &str {
        SOURCE
    }

    fn display_name(&self) -> &str {
        "Kilo"
    }

    fn detect(&self) -> ConnectorStatus {
        local_store::status(self.default_path())
    }

    fn default_path(&self) -> Option<PathBuf> {
        self.locations().into_iter().next()
    }

    fn fingerprint_paths(&self) -> Vec<PathBuf> {
        self.locations()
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
        let locations = match &options.path {
            Some(path) => vec![path.clone()],
            None => self.locations(),
        };
        let (sessions, read_record) =
            tokio::task::spawn_blocking(move || read_locations(&locations)).await?;
        record.append(read_record);
        Ok(local_store::select_and_redact(options, sessions))
    }
}

/// Read every location. One that fails is recorded and does not hide the rest.
fn read_locations(locations: &[PathBuf]) -> (Vec<Session>, ImportRecord) {
    let mut record = ImportRecord::default();
    let mut seen = HashSet::new();
    let mut sessions = Vec::new();
    for location in locations {
        let mut found = Vec::new();
        if let Some(database) = local_store::database_at(location, "kilo.db") {
            match read_database(&database) {
                Ok(mut stored) => found.append(&mut stored),
                Err(error) if is_transient_database_error(&error) => {
                    tracing::warn!(
                        "Transient failure reading {}: {error:#}",
                        database.display()
                    );
                    record.report_transient_failure();
                }
                Err(error) => {
                    tracing::warn!("Failed to read {}: {error:#}", database.display());
                    record.report_skipped_source(database);
                }
            }
        }
        // A directory with a task history index is a Cline store.
        if !location.join("state/taskHistory.json").exists()
            && let Ok(root) = std::fs::canonicalize(location)
        {
            found.extend(
                local_store::child_dirs(&root, &root.join("tasks"))
                    .iter()
                    .filter_map(|task| read_task(&root, task)),
            );
        }
        sessions.extend(
            found
                .into_iter()
                .filter(|session| seen.insert(session.id.clone())),
        );
    }
    (sessions, record)
}

fn is_transient_database_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            .is_some_and(|code| {
                matches!(
                    code,
                    rusqlite::ErrorCode::DatabaseBusy
                        | rusqlite::ErrorCode::DatabaseLocked
                        | rusqlite::ErrorCode::FileLockingProtocolFailed
                )
            })
    })
}

/// `tasks/<id>/api_conversation_history.json`, in Cline's format.
fn read_task(root: &Path, task: &Path) -> Option<Session> {
    let history = task.join("api_conversation_history.json");
    let entries = local_store::read_json(root, &history)?;
    let metadata =
        local_store::read_json(root, &task.join("task_metadata.json")).unwrap_or_default();
    let mut draft = Draft {
        external_id: task.file_name()?.to_str()?.to_string(),
        model: metadata["model_usage"]
            .as_array()
            .and_then(|usage| usage.last())
            .and_then(|usage| usage["model_id"].as_str())
            .map(String::from),
        ..Draft::default()
    };
    for entry in entries.as_array()? {
        let content = local_store::content_text(&entry["content"]);
        if content.trim().is_empty() {
            continue;
        }
        local_store::push_message(
            &mut draft.messages,
            MessageRole::from(entry["role"].as_str().unwrap_or_default()),
            content,
            entry["ts"].as_i64().and_then(local_store::epoch),
            local_store::tool_use_names(&entry["content"]),
        );
    }
    if draft.messages.is_empty() {
        return None;
    }
    // Entries usually carry no time of their own.
    if draft.messages.iter().all(|m| m.created_at.is_none()) {
        draft.ended_at = std::fs::metadata(&history)
            .and_then(|file| file.modified())
            .ok()
            .and_then(|modified| jiff::Timestamp::try_from(modified).ok());
        draft.started_at = draft.ended_at;
    }
    Some(draft.into_session(SOURCE, &history))
}

fn read_database(database: &Path) -> Result<Vec<Session>> {
    let tables = ["session", "message", "part"];
    let Some(connection) = local_store::open_read_only(database, &tables)? else {
        return Ok(Vec::new());
    };

    let mut drafts: HashMap<String, Draft> = HashMap::new();
    let mut statement = connection.prepare(
        "SELECT id, title, directory, model, time_created, time_updated, parent_id FROM session",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let mut draft = Draft {
            external_id: row.get(0)?,
            title: row.get(1)?,
            project_path: row.get(2)?,
            model: row.get(3)?,
            started_at: local_store::column_timestamp(row, 4)?,
            ended_at: local_store::column_timestamp(row, 5)?,
            ..Draft::default()
        };
        if let Some(parent) = row.get::<_, Option<String>>(6)? {
            draft.extra.insert("parent_id".into(), parent.into());
        }
        drafts.insert(draft.external_id.clone(), draft);
    }

    let mut statement = connection.prepare(
        "SELECT m.session_id, m.id, json_extract(m.data, '$.role'), m.time_created, \
                json_extract(p.data, '$.text') \
         FROM message m JOIN part p ON p.message_id = m.id \
         WHERE CASE WHEN json_valid(p.data) AND json_valid(m.data) \
                    THEN json_extract(p.data, '$.type') IN ('text', 'reasoning') END \
         ORDER BY m.session_id, m.time_created, m.id, p.time_created, p.id",
    )?;
    let mut rows = statement.query([])?;
    let mut current: Option<String> = None;
    while let Some(row) = rows.next()? {
        let Some(draft) = drafts.get_mut(&row.get::<_, String>(0)?) else {
            continue;
        };
        let text = row.get::<_, Option<String>>(4)?.unwrap_or_default();
        if text.trim().is_empty() {
            continue;
        }
        let message_id: String = row.get(1)?;
        if current.as_ref() == Some(&message_id)
            && let Some(message) = draft.messages.last_mut()
        {
            message.content = format!("{}\n{text}", message.content);
            message.blocks = vec![ContentBlock::Text {
                text: message.content.clone(),
            }];
            continue;
        }
        current = Some(message_id);
        let role = row.get::<_, Option<String>>(2)?.unwrap_or_default();
        local_store::push_message(
            &mut draft.messages,
            MessageRole::from(role.as_str()),
            text,
            local_store::column_timestamp(row, 3)?,
            Vec::new(),
        );
    }

    Ok(drafts
        .into_values()
        .filter(|draft| !draft.messages.is_empty())
        .map(|draft| draft.into_session(SOURCE, database))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionCacheOutcome, SessionCachePolicy, SessionService};

    fn database(dir: &Path) -> PathBuf {
        let path = dir.join("kilo.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            r#"CREATE TABLE project (id TEXT, worktree TEXT, name TEXT);
             CREATE TABLE session (id TEXT, project_id TEXT, parent_id TEXT, slug TEXT,
                directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER,
                model TEXT);
             CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT,
                time_created INTEGER, data TEXT);
             INSERT INTO session VALUES ('shared','p',NULL,'s','/work','From database',
                1750000000000,1750000001000,'model-x');
             INSERT INTO message VALUES
                ('m1','shared',1,'{"role":"user"}'),
                ('m2','shared',2,'{"role":"assistant"}');
             INSERT INTO part VALUES
                ('p1','m1','shared',1,'{"type":"text","text":"question"}'),
                ('p2','m2','shared',2,'{"type":"reasoning","text":"thought"}'),
                ('p3','m2','shared',3,'{"type":"tool","text":"ignored"}'),
                ('p4','m2','shared',4,'{"type":"text","text":"answer"}'),
                ('p5','m2','shared',5,'not json');"#,
        )
        .unwrap();
        path
    }

    fn task(storage: &Path, id: &str) {
        let task = storage.join("tasks").join(id);
        std::fs::create_dir_all(&task).unwrap();
        std::fs::write(
            task.join("api_conversation_history.json"),
            r#"[{"role":"user","content":"from task"},
                {"role":"assistant","content":[{"type":"text","text":"done"},
                    {"type":"tool_use","name":"edit"}]}]"#,
        )
        .unwrap();
        std::fs::write(
            task.join("task_metadata.json"),
            r#"{"model_usage":[{"model_id":"model-y"}]}"#,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn merges_database_and_tasks_by_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("storage");
        task(&storage, "shared");
        task(&storage, "extension-only");
        let connector = KiloConnector::with_paths([database(dir.path()), storage]);
        let mut sessions = connector.import(&ImportOptions::new()).await.unwrap();
        sessions.sort_by(|a, b| a.external_id.cmp(&b.external_id));

        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "kilo:extension-only");
        assert_eq!(sessions[0].metadata.model.as_deref(), Some("model-y"));
        assert!(sessions[0].started_at.is_some());
        assert_eq!(sessions[1].title.as_deref(), Some("From database"));
        let got: Vec<_> = sessions[1]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(got, ["question", "thought\nanswer"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_linked_tasks_directory_does_not_escape_the_storage() {
        let outside = tempfile::tempdir().unwrap();
        task(outside.path(), "elsewhere");
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path().join("tasks"), dir.path().join("tasks")).unwrap();
        let connector = KiloConnector::with_paths([dir.path().to_path_buf()]);
        assert!(
            connector
                .import(&ImportOptions::new())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_cline_store_is_not_claimed() {
        let dir = tempfile::tempdir().unwrap();
        task(dir.path(), "cline-task");
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        std::fs::write(dir.path().join("state/taskHistory.json"), "[]").unwrap();
        let options = ImportOptions::new().with_path(dir.path().to_path_buf());
        let sessions = KiloConnector::default().import(&options).await.unwrap();
        assert!(sessions.is_empty());
    }

    #[tokio::test]
    async fn path_override_replaces_the_configured_store() {
        let dir = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let connector = KiloConnector::with_paths([database(dir.path())]);
        let options = ImportOptions::new().with_path(empty.path().to_path_buf());
        assert!(connector.import(&options).await.unwrap().is_empty());
    }

    fn registry(paths: impl IntoIterator<Item = PathBuf>) -> super::super::ConnectorRegistry {
        super::super::ConnectorRegistry::with_connectors(vec![Box::new(KiloConnector::with_paths(
            paths,
        ))])
    }

    #[tokio::test]
    async fn changing_a_non_first_store_invalidates_the_persistent_cache() {
        let dir = tempfile::tempdir().unwrap();
        let database = database(dir.path());
        let storage = dir.path().join("storage");
        task(&storage, "extension-one");
        let cache = dir.path().join("cache/sessions.json");

        let cold = SessionService::with_registry(registry([database.clone(), storage.clone()]));
        assert_eq!(
            cold.load_or_import_persistent(&cache, SessionCachePolicy::default())
                .await
                .unwrap(),
            SessionCacheOutcome::Rebuilt
        );
        assert_eq!(cold.list_sessions().await.len(), 2);

        let warm = SessionService::with_registry(registry([database.clone(), storage.clone()]));
        assert_eq!(
            warm.load_or_import_persistent(&cache, SessionCachePolicy::default())
                .await
                .unwrap(),
            SessionCacheOutcome::Hit
        );
        assert_eq!(warm.list_sessions().await.len(), 2);

        task(&storage, "extension-two");
        let changed = SessionService::with_registry(registry([database, storage]));
        assert_eq!(
            changed
                .load_or_import_persistent(&cache, SessionCachePolicy::default())
                .await
                .unwrap(),
            SessionCacheOutcome::Rebuilt
        );
        assert_eq!(changed.list_sessions().await.len(), 3);
    }

    #[tokio::test]
    async fn adding_a_second_store_invalidates_the_persistent_cache() {
        let dir = tempfile::tempdir().unwrap();
        let database = database(dir.path());
        let storage = dir.path().join("storage");
        let cache = dir.path().join("cache/sessions.json");

        let first = SessionService::with_registry(registry([database.clone()]));
        assert_eq!(
            first
                .load_or_import_persistent(&cache, SessionCachePolicy::default())
                .await
                .unwrap(),
            SessionCacheOutcome::Rebuilt
        );
        assert_eq!(first.list_sessions().await.len(), 1);

        task(&storage, "extension-one");
        let second = SessionService::with_registry(registry([database, storage]));
        assert_eq!(
            second
                .load_or_import_persistent(&cache, SessionCachePolicy::default())
                .await
                .unwrap(),
            SessionCacheOutcome::Rebuilt
        );
        assert_eq!(second.list_sessions().await.len(), 2);
    }

    #[tokio::test]
    async fn corrupt_database_is_recorded_as_a_skipped_cache_source() {
        let dir = tempfile::tempdir().unwrap();
        let corrupt = dir.path().join("kilo.db");
        std::fs::write(&corrupt, "not a SQLite database").unwrap();
        let storage = dir.path().join("storage");
        task(&storage, "extension-one");
        let cache = dir.path().join("cache/sessions.json");

        let service = SessionService::with_registry(registry([corrupt.clone(), storage.clone()]));
        assert_eq!(
            service
                .load_or_import_persistent(&cache, SessionCachePolicy::default())
                .await
                .unwrap(),
            SessionCacheOutcome::Rebuilt
        );
        assert_eq!(service.list_sessions().await.len(), 1);

        let envelope: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        let skipped = envelope["skipped_sources"].as_array().unwrap();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0]["path"].as_str(), corrupt.to_str());

        let warm = SessionService::with_registry(registry([corrupt, storage]));
        assert_eq!(
            warm.load_or_import_persistent(&cache, SessionCachePolicy::default())
                .await
                .unwrap(),
            SessionCacheOutcome::Hit
        );
        assert_eq!(warm.list_sessions().await.len(), 1);
    }

    #[tokio::test]
    async fn locked_database_keeps_the_other_stores_and_is_not_cached() {
        let dir = tempfile::tempdir().unwrap();
        let database = database(dir.path());
        let storage = dir.path().join("storage");
        task(&storage, "extension-one");
        let cache = dir.path().join("cache/sessions.json");
        let lock = rusqlite::Connection::open(&database).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        let service = SessionService::with_registry(registry([database, storage]));
        assert_eq!(
            service
                .load_or_import_persistent(&cache, SessionCachePolicy::default())
                .await
                .unwrap(),
            SessionCacheOutcome::Rebuilt
        );

        assert_eq!(service.list_sessions().await.len(), 1);
        assert!(!cache.exists(), "a transient failure must not be cached");
    }
}
