//! Antigravity session connector: reads `conversation_summaries.db`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;

use super::local_store::{self, Draft};
use super::{ConnectorStatus, ImportOptions, SessionConnector};
use crate::model::{MessageRole, Session};

const SOURCE: &str = "antigravity";

/// Antigravity connector.
#[derive(Debug, Default)]
pub struct AntigravityConnector {
    path: Option<PathBuf>,
}

impl AntigravityConnector {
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
        .map(|home| home.join(".gemini/antigravity/conversation_summaries.db"))
        .into_iter()
        .collect()
}

#[async_trait]
impl SessionConnector for AntigravityConnector {
    fn source_id(&self) -> &str {
        SOURCE
    }

    fn display_name(&self) -> &str {
        "Antigravity"
    }

    fn detect(&self) -> ConnectorStatus {
        local_store::status(self.default_path())
    }

    fn default_path(&self) -> Option<PathBuf> {
        local_store::resolve(None, self.path.as_ref(), defaults)
    }

    async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        let Some(database) =
            local_store::resolve(options.path.as_ref(), self.path.as_ref(), defaults).and_then(
                |location| local_store::database_at(&location, "conversation_summaries.db"),
            )
        else {
            return Ok(Vec::new());
        };
        local_store::import_blocking(options, move || read_database(&database)).await
    }
}

/// The first workspace of a JSON array, or of a comma or newline separated
/// list, as a plain path.
fn project_path(workspace_uris: &str) -> Option<String> {
    let first = match serde_json::from_str::<Vec<String>>(workspace_uris) {
        Ok(uris) => uris.into_iter().next()?,
        Err(_) => workspace_uris
            .split([',', '\n'])
            .map(str::trim)
            .find(|uri| !uri.is_empty())?
            .to_string(),
    };
    Some(match first.strip_prefix("file://") {
        Some(path) => local_store::percent_decode(path),
        None => first,
    })
    .filter(|path| !path.is_empty())
}

/// User and assistant text per conversation from the optional full-text
/// table, in chunk order.
fn read_bodies(
    connection: &rusqlite::Connection,
) -> rusqlite::Result<HashMap<String, Vec<(MessageRole, String)>>> {
    let mut bodies: HashMap<String, Vec<(MessageRole, String)>> = HashMap::new();
    if !local_store::has_table(connection, "conversations_fts")? {
        return Ok(bodies);
    }
    let mut statement = connection.prepare(
        "SELECT conversation_id, user_body, agent_body FROM conversations_fts \
         ORDER BY conversation_id, CAST(chunk_index AS INTEGER)",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let messages = bodies.entry(row.get(0)?).or_default();
        for (column, role) in [(1, MessageRole::User), (2, MessageRole::Assistant)] {
            if let Some(body) = row.get::<_, Option<String>>(column)?
                && !body.trim().is_empty()
            {
                messages.push((role, body));
            }
        }
    }
    Ok(bodies)
}

fn read_database(database: &Path) -> Result<Vec<Session>> {
    let tables = ["conversation_summaries"];
    let Some(connection) = local_store::open_read_only(database, &tables)? else {
        return Ok(Vec::new());
    };
    // The full-text table is an optional extra: without it, or when it cannot
    // be queried, the previews still make every conversation searchable.
    let mut bodies = read_bodies(&connection).unwrap_or_else(|error| {
        tracing::warn!("Antigravity full-text table is unreadable: {error}");
        HashMap::new()
    });

    let mut sessions = Vec::new();
    let mut statement = connection.prepare(
        "SELECT conversation_id, title, preview, last_modified_time, workspace_uris, \
                status, source, project_id, agent_name, parent_conversation_id \
         FROM conversation_summaries",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let modified = local_store::column_timestamp(row, 3)?;
        let mut draft = Draft {
            external_id: row.get(0)?,
            title: row.get(1)?,
            project_path: row
                .get::<_, Option<String>>(4)?
                .and_then(|uris| project_path(&uris)),
            started_at: modified,
            ended_at: modified,
            ..Draft::default()
        };
        for (column, key) in [
            (5, "status"),
            (6, "origin"),
            (7, "project_id"),
            (8, "agent_name"),
            (9, "parent_conversation_id"),
        ] {
            if let Some(value) = row.get::<_, Option<String>>(column)? {
                draft.extra.insert(key.into(), value.into());
            }
        }
        let mut messages = bodies.remove(&draft.external_id).unwrap_or_default();
        if messages.is_empty()
            && let Some(preview) = row.get::<_, Option<String>>(2)?
            && !preview.trim().is_empty()
        {
            messages.push((MessageRole::User, preview));
        }
        for (role, content) in messages {
            local_store::push_message(&mut draft.messages, role, content, None, Vec::new());
        }
        let titled = draft.title.as_deref().is_some_and(|t| !t.trim().is_empty());
        if titled || !draft.messages.is_empty() {
            sessions.push(draft.into_session(SOURCE, database));
        }
    }
    Ok(sessions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path, with_fts: bool) -> PathBuf {
        let path = dir.join("conversation_summaries.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT,
                preview TEXT, step_count INTEGER, last_modified_time TEXT,
                workspace_uris TEXT, status TEXT, source TEXT, project_id TEXT,
                agent_name TEXT, parent_conversation_id TEXT);
             INSERT INTO conversation_summaries VALUES
                ('full','Full','preview one',2,'2025-06-15 15:06:40',
                 '[\"file:///my%20work\"]',NULL,NULL,NULL,NULL,NULL),
                ('brief','Brief','preview two',1,'2025-06-15T15:06:41Z',
                 'file:///a,file:///b',NULL,NULL,NULL,NULL,NULL),
                ('titled','Only a title',NULL,0,NULL,NULL,NULL,NULL,NULL,NULL,NULL);",
        )
        .unwrap();
        if with_fts {
            db.execute_batch(
                "CREATE VIRTUAL TABLE conversations_fts USING fts5(conversation_id,
                    chunk_index, title, workspace, project, user_body, agent_body);
                 INSERT INTO conversations_fts (conversation_id, chunk_index, user_body,
                    agent_body) VALUES ('full', 10, 'later', ''), ('full', 2, 'ask', 'reply');",
            )
            .unwrap();
        }
        path
    }

    async fn import(path: PathBuf) -> Vec<Session> {
        let mut sessions = AntigravityConnector::with_path(path)
            .import(&ImportOptions::new())
            .await
            .unwrap();
        sessions.sort_by(|a, b| a.external_id.cmp(&b.external_id));
        sessions
    }

    fn contents(session: &Session) -> Vec<&str> {
        session
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect()
    }

    #[tokio::test]
    async fn prefers_full_text_chunks_and_falls_back_to_the_preview() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = import(fixture(dir.path(), true)).await;

        assert_eq!(sessions.len(), 3);
        assert_eq!(contents(&sessions[0]), ["preview two"]);
        assert_eq!(sessions[0].metadata.project_path.as_deref(), Some("/a"));
        assert_eq!(contents(&sessions[1]), ["ask", "reply", "later"]);
        assert_eq!(
            sessions[1].metadata.project_path.as_deref(),
            Some("/my work")
        );
        assert!(sessions[2].messages.is_empty());
    }

    #[tokio::test]
    async fn works_without_the_full_text_table() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = import(fixture(dir.path(), false)).await;
        assert_eq!(contents(&sessions[1]), ["preview one"]);
    }

    #[tokio::test]
    async fn path_override_replaces_the_configured_store() {
        let dir = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let connector = AntigravityConnector::with_path(fixture(dir.path(), false));
        let options = ImportOptions::new().with_path(empty.path().to_path_buf());
        assert!(connector.import(&options).await.unwrap().is_empty());
    }
}
