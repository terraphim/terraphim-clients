//! MiniMax session connector: reads `v2/sqlite/runtime-state.sqlite`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;

use super::local_store::{self, Draft};
use super::{ConnectorStatus, ImportOptions, SessionConnector};
use crate::model::{MessageRole, Session};

const SOURCE: &str = "minimax";

/// MiniMax connector.
#[derive(Debug, Default)]
pub struct MinimaxConnector {
    path: Option<PathBuf>,
}

impl MinimaxConnector {
    /// Read from `path` instead of the default location.
    #[must_use]
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
        }
    }
}

fn defaults() -> Vec<PathBuf> {
    dirs::home_dir()
        .map(|home| home.join(".minimax/v2/sqlite/runtime-state.sqlite"))
        .into_iter()
        .collect()
}

#[async_trait]
impl SessionConnector for MinimaxConnector {
    fn source_id(&self) -> &str {
        SOURCE
    }

    fn display_name(&self) -> &str {
        "MiniMax"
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
                .and_then(|location| local_store::database_at(&location, "runtime-state.sqlite"))
        else {
            return Ok(Vec::new());
        };
        local_store::import_blocking(options, move || read_database(&database)).await
    }
}

fn read_database(database: &Path) -> Result<Vec<Session>> {
    let tables = ["local_runtime_sessions", "local_runtime_message_rows"];
    let Some(connection) = local_store::open_read_only(database, &tables)? else {
        return Ok(Vec::new());
    };

    let mut drafts: HashMap<String, Draft> = HashMap::new();
    let mut statement = connection.prepare(
        "SELECT session_id, title, COALESCE(NULLIF(project_workspace_dir, ''), workspace_dir), \
                created_at_ms, updated_at_ms, agent_name, runtime, archived, parent_session_id \
         FROM local_runtime_sessions",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let mut draft = Draft {
            external_id: row.get(0)?,
            title: row.get(1)?,
            project_path: row.get(2)?,
            started_at: local_store::column_timestamp(row, 3)?,
            ended_at: local_store::column_timestamp(row, 4)?,
            ..Draft::default()
        };
        for (column, key) in [(5, "agent_name"), (6, "runtime"), (8, "parent_session_id")] {
            if let Some(value) = row.get::<_, Option<String>>(column)? {
                draft.extra.insert(key.into(), value.into());
            }
        }
        if row.get::<_, Option<i64>>(7)?.unwrap_or(0) != 0 {
            draft.extra.insert("archived".into(), true.into());
        }
        drafts.insert(draft.external_id.clone(), draft);
    }

    let mut statement = connection.prepare(
        "SELECT session_id, role, created_at_ms, \
                json_extract(data_json, '$.msg_content'), \
                json_extract(data_json, '$.thinking_content'), \
                json_extract(data_json, '$.tool_calls'), \
                json_extract(data_json, '$.timestamp') \
         FROM local_runtime_message_rows WHERE json_valid(data_json) \
         ORDER BY session_id, created_at_ms, id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let Some(draft) = drafts.get_mut(&row.get::<_, String>(0)?) else {
            continue;
        };
        let text: Option<String> = row.get(3)?;
        let thinking: Option<String> = row.get(4)?;
        let content = [thinking, text]
            .into_iter()
            .flatten()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if content.is_empty() {
            continue;
        }
        let role = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let tools = row
            .get::<_, Option<String>>(5)?
            .and_then(|calls| serde_json::from_str::<Vec<serde_json::Value>>(&calls).ok())
            .into_iter()
            .flatten()
            .filter_map(|call| call["tool_name"].as_str().map(String::from))
            .collect();
        let created_at = match local_store::column_timestamp(row, 2)? {
            Some(created_at) => Some(created_at),
            None => local_store::column_timestamp(row, 6)?,
        };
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
        let path = dir.join("runtime-state.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE local_runtime_sessions (session_id TEXT PRIMARY KEY, title TEXT,
                workspace_dir TEXT, project_workspace_dir TEXT, agent_name TEXT, runtime TEXT,
                created_at_ms INTEGER, updated_at_ms INTEGER, archived INTEGER,
                parent_session_id TEXT, record_json TEXT);
             CREATE TABLE local_runtime_message_rows (id INTEGER PRIMARY KEY, session_id TEXT,
                msg_id TEXT, role TEXT, turn_id TEXT, created_at_ms INTEGER, data_json TEXT);
             INSERT INTO local_runtime_sessions VALUES
                ('s1','Title','/ws','',  'agent','rt',1750000000000,1750000001000,0,NULL,'{}');",
        )
        .unwrap();
        for (role, data) in [
            ("user", serde_json::json!({"msg_content":"question"})),
            (
                "assistant",
                serde_json::json!({"msg_content":"", "thinking_content":""}),
            ),
            (
                "assistant",
                serde_json::json!({"msg_content":"answer","thinking_content":"pondering",
                    "tool_calls":[{"tool_name":"shell","tool_call_id":"c"}]}),
            ),
        ] {
            db.execute(
                "INSERT INTO local_runtime_message_rows
                 (session_id, role, created_at_ms, data_json) VALUES ('s1', ?1, 1750000000000, ?2)",
                [role.to_string(), data.to_string()],
            )
            .unwrap();
        }
        path
    }

    #[tokio::test]
    async fn imports_text_thinking_and_tool_names() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let connector = MinimaxConnector::default();
        let options = ImportOptions::new().with_path(dir.path().to_path_buf());
        let sessions = connector.import(&options).await.unwrap();

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "minimax:s1");
        assert_eq!(sessions[0].metadata.project_path.as_deref(), Some("/ws"));
        assert_eq!(sessions[0].messages.len(), 2);
        assert_eq!(sessions[0].messages[1].content, "pondering\nanswer");
        assert_eq!(sessions[0].messages[1].extra["tools"][0], "shell");
    }

    #[tokio::test]
    async fn path_override_replaces_the_configured_store() {
        let dir = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let connector = MinimaxConnector::with_path(fixture(dir.path()));
        let options = ImportOptions::new().with_path(empty.path().to_path_buf());
        assert!(connector.import(&options).await.unwrap().is_empty());
    }
}
