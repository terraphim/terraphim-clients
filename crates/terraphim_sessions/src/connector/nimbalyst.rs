//! Nimbalyst session connector: reads `sqlite-db/nimbalyst.sqlite`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;

use super::local_store::{self, Draft};
use super::{ConnectorStatus, ImportOptions, SessionConnector};
use crate::model::{MessageRole, Session};

const SOURCE: &str = "nimbalyst";

/// Nimbalyst connector.
#[derive(Debug, Default)]
pub struct NimbalystConnector {
    path: Option<PathBuf>,
}

impl NimbalystConnector {
    /// Read from `path` instead of the default location.
    #[must_use]
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
        }
    }
}

/// `config_dir` is `Application Support` on macOS and `XDG_CONFIG_HOME` on
/// Linux; the data directory covers the other Linux location.
fn defaults() -> Vec<PathBuf> {
    [
        dirs::config_dir(),
        dirs::home_dir().map(|home| home.join(".config")),
        dirs::data_local_dir(),
    ]
    .into_iter()
    .flatten()
    .map(|base| base.join("@nimbalyst/electron/sqlite-db/nimbalyst.sqlite"))
    .collect()
}

#[async_trait]
impl SessionConnector for NimbalystConnector {
    fn source_id(&self) -> &str {
        SOURCE
    }

    fn display_name(&self) -> &str {
        "Nimbalyst"
    }

    fn detect(&self) -> ConnectorStatus {
        local_store::status(self.default_path())
    }

    fn default_path(&self) -> Option<PathBuf> {
        local_store::resolve(None, self.path.as_ref(), defaults)
    }

    async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        let Some(database) =
            local_store::resolve(options.path.as_ref(), self.path.as_ref(), defaults)
                .and_then(|location| local_store::database_at(&location, "nimbalyst.sqlite"))
        else {
            return Ok(Vec::new());
        };
        local_store::import_blocking(options, move || read_database(&database)).await
    }
}

/// Text of a message without `searchable_text`: the prompt of an input, or
/// the text blocks of an output. Content that is not JSON is used as it is.
fn message_text(content: &str, input: bool) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(content) else {
        return content.to_string();
    };
    if input {
        value["prompt"].as_str().unwrap_or_default().to_string()
    } else {
        local_store::content_text(&value["message"]["content"])
    }
}

fn read_database(database: &Path) -> Result<Vec<Session>> {
    let tables = ["ai_sessions", "ai_agent_messages"];
    let Some(connection) = local_store::open_read_only(database, &tables)? else {
        return Ok(Vec::new());
    };

    let mut drafts: HashMap<String, Draft> = HashMap::new();
    let mut statement = connection.prepare(
        "SELECT id, title, workspace_id, model, created_at, \
                COALESCE(last_activity, updated_at), provider, parent_session_id, is_archived \
         FROM ai_sessions",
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
        for (column, key) in [(6, "provider"), (7, "parent_session_id")] {
            if let Some(value) = row.get::<_, Option<String>>(column)? {
                draft.extra.insert(key.into(), value.into());
            }
        }
        if row.get::<_, Option<i64>>(8)?.unwrap_or(0) != 0 {
            draft.extra.insert("archived".into(), true.into());
        }
        drafts.insert(draft.external_id.clone(), draft);
    }

    let mut statement = connection.prepare(
        "SELECT session_id, direction, searchable_text, content, created_at \
         FROM ai_agent_messages WHERE COALESCE(hidden, 0) = 0 ORDER BY id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let Some(draft) = drafts.get_mut(&row.get::<_, String>(0)?) else {
            continue;
        };
        let role = match row.get::<_, Option<String>>(1)?.as_deref() {
            Some("input") => MessageRole::User,
            Some("output") => MessageRole::Assistant,
            _ => MessageRole::Other,
        };
        let content = match row.get::<_, Option<String>>(2)? {
            Some(text) if !text.trim().is_empty() => text,
            _ => message_text(
                &row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                role == MessageRole::User,
            ),
        };
        if content.trim().is_empty() {
            continue;
        }
        local_store::push_message(
            &mut draft.messages,
            role,
            content,
            local_store::column_timestamp(row, 4)?,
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

    fn fixture(dir: &Path) -> PathBuf {
        let path = dir.join("nimbalyst.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE ai_sessions (id TEXT PRIMARY KEY, workspace_id TEXT, file_path TEXT,
                provider TEXT, model TEXT, title TEXT, created_at TEXT, updated_at TEXT,
                last_activity TEXT, is_archived INTEGER, parent_session_id TEXT);
             CREATE TABLE ai_agent_messages (id INTEGER PRIMARY KEY, session_id TEXT,
                created_at TEXT, source TEXT, direction TEXT, content TEXT, hidden INTEGER,
                searchable INTEGER, searchable_text TEXT, message_kind TEXT);
             INSERT INTO ai_sessions VALUES ('s1','/ws',NULL,'p','model-x','Title',
                '2025-06-15T15:06:40.000Z','2025-06-15 15:06:41',NULL,0,NULL);",
        )
        .unwrap();
        let output = serde_json::json!({"message":{"content":[
            {"type":"text","text":"from blocks"},{"type":"tool_use","name":"x"}]}});
        for (direction, content, hidden, searchable) in [
            ("input", r#"{"prompt":"from prompt"}"#.to_string(), 0, None),
            ("output", output.to_string(), 0, None),
            ("output", "plain".to_string(), 0, Some("preferred")),
            ("output", "secret".to_string(), 1, Some("hidden")),
        ] {
            db.execute(
                "INSERT INTO ai_agent_messages
                 (session_id, direction, content, hidden, searchable_text)
                 VALUES ('s1', ?1, ?2, ?3, ?4)",
                rusqlite::params![direction, content, hidden, searchable],
            )
            .unwrap();
        }
        path
    }

    #[tokio::test]
    async fn imports_visible_messages() {
        let dir = tempfile::tempdir().unwrap();
        let connector = NimbalystConnector::with_path(fixture(dir.path()));
        let sessions = connector.import(&ImportOptions::new()).await.unwrap();

        assert_eq!(sessions.len(), 1);
        let got: Vec<_> = sessions[0]
            .messages
            .iter()
            .map(|m| (m.role.clone(), m.content.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (MessageRole::User, "from prompt"),
                (MessageRole::Assistant, "from blocks"),
                (MessageRole::Assistant, "preferred"),
            ]
        );
        assert_eq!(sessions[0].ended_at, local_store::epoch(1_750_000_001));
    }

    #[tokio::test]
    async fn path_override_replaces_the_configured_store() {
        let dir = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let connector = NimbalystConnector::with_path(fixture(dir.path()));
        let options = ImportOptions::new().with_path(empty.path().to_path_buf());
        assert!(connector.import(&options).await.unwrap().is_empty());
    }
}
