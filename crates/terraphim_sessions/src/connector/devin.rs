//! Devin CLI session connector: reads `cli/sessions.db`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;

use super::local_store::{self, Draft};
use super::{ConnectorStatus, ImportOptions, SessionConnector};
use crate::model::{ContentBlock, MessageRole, Session};

const SOURCE: &str = "devin";

/// Devin connector.
#[derive(Debug, Default)]
pub struct DevinConnector {
    path: Option<PathBuf>,
}

impl DevinConnector {
    /// Read from `path` instead of the default location.
    #[must_use]
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
        }
    }
}

fn defaults() -> Vec<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .into_iter()
        .chain(dirs::home_dir().map(|home| home.join(".local/share")))
        .map(|base| base.join("devin/cli/sessions.db"))
        .collect()
}

#[async_trait]
impl SessionConnector for DevinConnector {
    fn source_id(&self) -> &str {
        SOURCE
    }

    fn display_name(&self) -> &str {
        "Devin"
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
                .and_then(|location| local_store::database_at(&location, "sessions.db"))
        else {
            return Ok(Vec::new());
        };
        local_store::import_blocking(options, move || read_database(&database)).await
    }
}

fn read_database(database: &Path) -> Result<Vec<Session>> {
    let tables = ["sessions", "message_nodes"];
    let Some(connection) = local_store::open_read_only(database, &tables)? else {
        return Ok(Vec::new());
    };

    let mut drafts: HashMap<String, Draft> = HashMap::new();
    let mut statement = connection.prepare(
        "SELECT id, title, working_directory, model, created_at, last_activity_at, \
                hidden, agent_mode, backend_type FROM sessions",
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
        if row.get::<_, Option<i64>>(6)?.unwrap_or(0) != 0 {
            draft.extra.insert("hidden".into(), true.into());
        }
        for (column, key) in [(7, "agent_mode"), (8, "backend_type")] {
            if let Some(value) = row.get::<_, Option<String>>(column)? {
                draft.extra.insert(key.into(), value.into());
            }
        }
        drafts.insert(draft.external_id.clone(), draft);
    }

    // A message is stored again in every branch of the session's node forest
    // that contains it, so it is kept once: first position, latest content.
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    let mut statement = connection.prepare(
        "SELECT session_id, \
                json_extract(chat_message, '$.message_id'), \
                json_extract(chat_message, '$.role'), \
                json_extract(chat_message, '$.content'), \
                json_extract(chat_message, '$.tool_calls'), \
                json_extract(chat_message, '$.metadata.created_at'), created_at \
         FROM message_nodes WHERE json_valid(chat_message) \
         ORDER BY session_id, row_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let session_id: String = row.get(0)?;
        let Some(draft) = drafts.get_mut(&session_id) else {
            continue;
        };
        let content = row.get::<_, Option<String>>(3)?.unwrap_or_default();
        if content.trim().is_empty() {
            continue;
        }
        let role = row.get::<_, Option<String>>(2)?.unwrap_or_default();
        let tools: Vec<String> = row
            .get::<_, Option<String>>(4)?
            .and_then(|calls| serde_json::from_str::<Vec<serde_json::Value>>(&calls).ok())
            .into_iter()
            .flatten()
            .filter_map(|call| call["name"].as_str().map(String::from))
            .collect();
        let created_at = match local_store::column_timestamp(row, 5)? {
            Some(created_at) => Some(created_at),
            None => local_store::column_timestamp(row, 6)?,
        };
        if let Some(message_id) = row.get::<_, Option<String>>(1)? {
            let index = *seen
                .entry((session_id, message_id))
                .or_insert(draft.messages.len());
            if let Some(message) = draft.messages.get_mut(index) {
                // A duplicate node is a newer copy of the same message: the
                // first position is kept, every parsed field is replaced.
                message.role = MessageRole::from(role.as_str());
                message.blocks = vec![ContentBlock::Text {
                    text: content.clone(),
                }];
                message.content = content;
                message.created_at = created_at;
                message.extra = local_store::tools_extra(&tools);
                continue;
            }
        }
        local_store::push_message(
            &mut draft.messages,
            MessageRole::from(role.as_str()),
            content,
            created_at,
            tools,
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
        let path = dir.join("sessions.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_directory TEXT,
                backend_type TEXT, model TEXT, agent_mode TEXT, created_at INTEGER,
                last_activity_at INTEGER, title TEXT, hidden INTEGER);
             CREATE TABLE message_nodes (row_id INTEGER PRIMARY KEY, session_id TEXT,
                node_id INTEGER, parent_node_id INTEGER, chat_message TEXT,
                created_at INTEGER, metadata TEXT);
             INSERT INTO sessions VALUES
                ('s1','/work','b','model-x','normal',1750000000,1750000000500,'Title',0),
                ('empty','/work','b','model-x','normal',1750000000,1750000000,NULL,0);",
        )
        .unwrap();
        for message in [
            serde_json::json!({"message_id":"m1","role":"user","content":"question"}),
            serde_json::json!({"message_id":"m2","role":"user","content":"draft"}),
            serde_json::json!({"message_id":"m3","role":"assistant","content":"",
                "tool_calls":[{"id":"c","name":"read","arguments":{}}]}),
            serde_json::json!({"message_id":"m2","role":"assistant","content":"answer",
                "tool_calls":[{"id":"c","name":"read","arguments":{}}],
                "metadata":{"created_at":"2025-06-15T15:06:42Z"}}),
            serde_json::json!({"message_id":"m4","role":"tool","content":"output",
                "metadata":{"created_at":"2025-06-15T15:06:41.000000001Z"}}),
            serde_json::json!({"message_id":"m5","role":"user","content":"bad time",
                "metadata":{"created_at":"not a time"}}),
        ] {
            db.execute(
                "INSERT INTO message_nodes (session_id, chat_message, created_at)
                 VALUES ('s1', ?1, 1750000000)",
                [message.to_string()],
            )
            .unwrap();
        }
        path
    }

    #[tokio::test]
    async fn imports_each_message_once_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let connector = DevinConnector::with_path(fixture(dir.path()));
        let sessions = connector.import(&ImportOptions::new()).await.unwrap();

        assert_eq!(sessions.len(), 1, "a session without messages is dropped");
        let session = &sessions[0];
        assert_eq!(session.id, "devin:s1");
        assert_eq!(session.title.as_deref(), Some("Title"));
        assert_eq!(session.metadata.project_path.as_deref(), Some("/work"));
        assert_eq!(session.ended_at, local_store::epoch(1_750_000_000_500));
        let got: Vec<_> = session
            .messages
            .iter()
            .map(|m| (m.role.clone(), m.content.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (MessageRole::User, "question"),
                (MessageRole::Assistant, "answer"),
                (MessageRole::Tool, "output"),
                (MessageRole::User, "bad time"),
            ]
        );
        // The final branch copy of m2 wins every field: the first copy was a
        // user message without a timestamp or tools.
        let m2 = &session.messages[1];
        assert_eq!(
            m2.created_at,
            "2025-06-15T15:06:42Z".parse().ok(),
            "duplicate copy timestamp must replace the original"
        );
        assert_eq!(m2.extra["tools"], serde_json::json!(["read"]));
        assert_eq!(
            session.messages[2].created_at,
            "2025-06-15T15:06:41.000000001Z".parse().ok()
        );
        assert_eq!(
            session.messages[3].created_at,
            local_store::epoch(1_750_000_000)
        );
    }

    #[tokio::test]
    async fn import_honours_since_and_until_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let connector = DevinConnector::with_path(fixture(dir.path()));
        // The fixture session starts at epoch 1_750_000_000.
        let after_start = jiff::Timestamp::from_second(1_750_000_001).ok();
        let before_start = jiff::Timestamp::from_second(1_749_999_999).ok();
        let at_start = jiff::Timestamp::from_second(1_750_000_000).ok();

        let mut options = ImportOptions::new();
        options.since = after_start;
        assert!(connector.import(&options).await.unwrap().is_empty());

        options.since = None;
        options.until = before_start;
        assert!(connector.import(&options).await.unwrap().is_empty());

        options.since = at_start;
        options.until = at_start;
        let sessions = connector.import(&options).await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "devin:s1");
    }

    #[tokio::test]
    async fn path_override_replaces_the_configured_store() {
        let dir = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let connector = DevinConnector::with_path(fixture(dir.path()));
        let options = ImportOptions::new().with_path(empty.path().to_path_buf());
        assert!(connector.import(&options).await.unwrap().is_empty());
    }
}
