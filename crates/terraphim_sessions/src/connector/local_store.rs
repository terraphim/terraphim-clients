//! Helpers shared by the connectors that read another agent's local store.
//!
//! Everything here is read-only: SQLite databases are opened without write
//! access and directory listings never follow symbolic links.

use std::path::{Path, PathBuf};

use super::ImportOptions;
use crate::model::{ContentBlock, Message, MessageRole, Session, SessionMetadata};

/// Largest transcript file that is read into memory.
#[cfg(any(feature = "grok-connector", feature = "kilo-connector"))]
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// The location to read: the caller's override, then the constructor's
/// path, then the first default that exists.
#[cfg(any(
    feature = "minimax-connector",
    feature = "devin-connector",
    feature = "grok-connector",
    feature = "nimbalyst-connector",
    feature = "antigravity-connector"
))]
pub(super) fn resolve(
    requested: Option<&PathBuf>,
    configured: Option<&PathBuf>,
    defaults: impl FnOnce() -> Vec<PathBuf>,
) -> Option<PathBuf> {
    requested
        .or(configured)
        .cloned()
        .or_else(|| defaults().into_iter().find(|path| path.exists()))
}

/// The database named by `location`, which may be the file itself or a
/// directory that holds `file_name`.
#[cfg(any(
    feature = "minimax-connector",
    feature = "devin-connector",
    feature = "nimbalyst-connector",
    feature = "kilo-connector",
    feature = "antigravity-connector"
))]
pub(super) fn database_at(location: &Path, file_name: &str) -> Option<PathBuf> {
    if location.is_dir() {
        Some(location.join(file_name)).filter(|path| path.is_file())
    } else {
        location.is_file().then(|| location.to_path_buf())
    }
}

/// Open a database read-only and check that it has the expected tables.
/// Returns `None` for a database that belongs to something else.
#[cfg(any(
    feature = "minimax-connector",
    feature = "devin-connector",
    feature = "nimbalyst-connector",
    feature = "kilo-connector",
    feature = "antigravity-connector"
))]
pub(super) fn open_read_only(
    path: &Path,
    tables: &[&str],
) -> anyhow::Result<Option<rusqlite::Connection>> {
    use rusqlite::{Connection, OpenFlags};

    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // The owning agent may be writing while we read.
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    for table in tables {
        if !has_table(&connection, table)? {
            return Ok(None);
        }
    }
    Ok(Some(connection))
}

#[cfg(any(
    feature = "minimax-connector",
    feature = "devin-connector",
    feature = "nimbalyst-connector",
    feature = "kilo-connector",
    feature = "antigravity-connector"
))]
pub(super) fn has_table(connection: &rusqlite::Connection, table: &str) -> rusqlite::Result<bool> {
    connection
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
        .exists([table])
}

/// A timestamp column that may hold an epoch number or a date string.
#[cfg(any(
    feature = "minimax-connector",
    feature = "devin-connector",
    feature = "nimbalyst-connector",
    feature = "kilo-connector",
    feature = "antigravity-connector"
))]
pub(super) fn column_timestamp(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<jiff::Timestamp>> {
    use rusqlite::types::ValueRef;

    Ok(match row.get_ref(index)? {
        ValueRef::Integer(value) => epoch(value),
        ValueRef::Real(value) => epoch(value as i64),
        ValueRef::Text(value) => std::str::from_utf8(value).ok().and_then(parse_timestamp),
        ValueRef::Null | ValueRef::Blob(_) => None,
    })
}

/// Epoch seconds, or milliseconds when too large to be seconds.
pub(super) fn epoch(value: i64) -> Option<jiff::Timestamp> {
    if value <= 0 {
        None
    } else if value >= 1_000_000_000_000 {
        jiff::Timestamp::from_millisecond(value).ok()
    } else {
        jiff::Timestamp::from_second(value).ok()
    }
}

/// RFC 3339, `YYYY-MM-DD HH:MM:SS` (taken as UTC) or an epoch number.
pub(super) fn parse_timestamp(text: &str) -> Option<jiff::Timestamp> {
    let text = text.trim();
    if let Ok(number) = text.parse::<i64>() {
        return epoch(number);
    }
    text.parse()
        .ok()
        .or_else(|| format!("{}Z", text.replacen(' ', "T", 1)).parse().ok())
}

/// Decode `%XX` escapes; anything malformed is kept as written.
#[cfg(any(feature = "grok-connector", feature = "antigravity-connector"))]
pub(super) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Whether `path` still lies under the canonical `root` once every link on the
/// way has been resolved.
#[cfg(any(feature = "grok-connector", feature = "kilo-connector"))]
fn is_within(root: &Path, path: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|path| path.starts_with(root))
}

/// Real sub-directories of `path` (symbolic links excluded), sorted. Nothing
/// is listed when `path` leads outside `root`.
#[cfg(any(feature = "grok-connector", feature = "kilo-connector"))]
pub(super) fn child_dirs(root: &Path, path: &Path) -> Vec<PathBuf> {
    if !is_within(root, path) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut directories: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    directories.sort();
    directories
}

/// Contents of a regular file of reasonable size under `root`. A symbolic link
/// is not followed, so a store cannot point the importer at another file.
#[cfg(any(feature = "grok-connector", feature = "kilo-connector"))]
pub(super) fn read_regular_file(root: &Path, path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES || !is_within(root, path) {
        return None;
    }
    std::fs::read(path).ok()
}

#[cfg(any(feature = "grok-connector", feature = "kilo-connector"))]
pub(super) fn read_json(root: &Path, path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&read_regular_file(root, path)?).ok()
}

/// Text of a `content` field: a string, or the `text` blocks of an array.
#[cfg(any(
    feature = "grok-connector",
    feature = "kilo-connector",
    feature = "nimbalyst-connector"
))]
pub(super) fn content_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Names of the `tool_use` blocks in a `content` array.
#[cfg(any(feature = "grok-connector", feature = "kilo-connector"))]
pub(super) fn tool_use_names(content: &serde_json::Value) -> Vec<String> {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "tool_use")
        .filter_map(|block| block["name"].as_str().map(String::from))
        .collect()
}

/// The `extra` field for a message: the tool names under `tools`, or
/// `Null` when there were none.
pub(super) fn tools_extra(tools: &[String]) -> serde_json::Value {
    if tools.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::json!({ "tools": tools })
    }
}

/// Append a text message. Tool arguments are deliberately not kept: only
/// the tool names, under `extra.tools`.
pub(super) fn push_message(
    messages: &mut Vec<Message>,
    role: MessageRole,
    content: String,
    created_at: Option<jiff::Timestamp>,
    tools: Vec<String>,
) {
    let extra = tools_extra(&tools);
    messages.push(Message {
        idx: messages.len(),
        role,
        author: None,
        blocks: vec![ContentBlock::Text {
            text: content.clone(),
        }],
        content,
        created_at,
        extra,
    });
}

/// The parts of a session that each store supplies.
#[derive(Default)]
pub(super) struct Draft {
    pub external_id: String,
    pub title: Option<String>,
    pub project_path: Option<String>,
    pub model: Option<String>,
    pub started_at: Option<jiff::Timestamp>,
    pub ended_at: Option<jiff::Timestamp>,
    pub messages: Vec<Message>,
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Draft {
    /// Build the session, filling a missing title and times from messages.
    pub(super) fn into_session(self, source: &str, source_path: &Path) -> Session {
        let title = self
            .title
            .filter(|title| !title.trim().is_empty())
            .or_else(|| {
                self.messages
                    .iter()
                    .find(|message| message.role == MessageRole::User)
                    .map(|message| {
                        // Redact before cutting, or a secret cut in half
                        // would no longer match its pattern.
                        let line = message.content.lines().next().unwrap_or_default();
                        crate::redaction::redact_session_content(line)
                            .chars()
                            .take(80)
                            .collect()
                    })
            });
        let started_at = self
            .started_at
            .or_else(|| self.messages.iter().find_map(|m| m.created_at));
        let ended_at = self
            .ended_at
            .or_else(|| self.messages.iter().rev().find_map(|m| m.created_at));
        Session {
            id: format!("{source}:{}", self.external_id),
            source: source.to_string(),
            external_id: self.external_id,
            title,
            source_path: source_path.to_path_buf(),
            started_at,
            ended_at,
            messages: self.messages,
            metadata: SessionMetadata::new(
                self.project_path,
                self.model,
                vec![source.to_string()],
                serde_json::Value::Object(self.extra),
            ),
        }
    }
}

/// Run a blocking store reader off the async runtime and apply
/// [`select_and_redact`] to the sessions it returns.
#[cfg(any(
    test,
    feature = "minimax-connector",
    feature = "devin-connector",
    feature = "grok-connector",
    feature = "nimbalyst-connector",
    feature = "antigravity-connector"
))]
pub(super) async fn import_blocking(
    options: &ImportOptions,
    read: impl FnOnce() -> anyhow::Result<Vec<Session>> + Send + 'static,
) -> anyhow::Result<Vec<Session>> {
    let sessions = tokio::task::spawn_blocking(read).await??;
    Ok(select_and_redact(options, sessions))
}

/// Keep the sessions inside the requested time window, keep the newest up to
/// the limit, and redact them.
///
/// Time bounds are applied to `Session::started_at` and are inclusive: a
/// session is dropped only when `started_at` is earlier than `since` or
/// later than `until`. A session without a timestamp is always kept, the
/// same rule the native Claude connector uses. When `since > until` only
/// sessions without a timestamp survive.
pub(super) fn select_and_redact(
    options: &ImportOptions,
    mut sessions: Vec<Session>,
) -> Vec<Session> {
    sessions.retain(|session| {
        session.started_at.is_none_or(|started| {
            options.since.is_none_or(|since| started >= since)
                && options.until.is_none_or(|until| started <= until)
        })
    });
    sessions.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    if let Some(limit) = options.limit {
        sessions.truncate(limit);
    }
    crate::redaction::redact_sessions(&mut sessions);
    sessions
}

/// Detection for a store whose presence is the existence of one path.
pub(super) fn status(path: Option<PathBuf>) -> super::ConnectorStatus {
    match path {
        Some(path) if path.exists() => super::ConnectorStatus::Available {
            path,
            sessions_estimate: None,
        },
        _ => super::ConnectorStatus::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_accept_seconds_milliseconds_and_dates() {
        let expected = jiff::Timestamp::from_second(1_750_000_000).unwrap();
        for text in [
            "1750000000",
            "1750000000000",
            "2025-06-15T15:06:40Z",
            "2025-06-15 15:06:40",
            "2025-06-15T16:06:40+01:00",
        ] {
            assert_eq!(parse_timestamp(text), Some(expected), "{text}");
        }
        assert_eq!(parse_timestamp("yesterday"), None);
        assert_eq!(epoch(0), None);
    }

    #[cfg(any(feature = "grok-connector", feature = "antigravity-connector"))]
    #[test]
    fn percent_decoding_keeps_malformed_escapes() {
        assert_eq!(percent_decode("%2Fa%20b%C3%A9"), "/a b\u{e9}");
        assert_eq!(percent_decode("100%_%+1%"), "100%_%+1%");
    }

    #[cfg(feature = "devin-connector")]
    #[test]
    fn read_only_open_rejects_writes_and_foreign_databases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a #?.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE mine (id TEXT)")
            .unwrap();

        let connection = open_read_only(&path, &["mine"]).unwrap().unwrap();
        assert!(connection.execute("DELETE FROM mine", []).is_err());
        assert!(open_read_only(&path, &["theirs"]).unwrap().is_none());
        assert!(open_read_only(&dir.path().join("absent.db"), &[]).is_err());
        assert!(!dir.path().join("absent.db").exists());
    }

    #[tokio::test]
    async fn import_blocking_keeps_the_newest_and_redacts() {
        let secret = format!("sk-{}", "a1".repeat(20));
        let line = format!("use {secret} now");
        let options = ImportOptions::new().with_limit(1);
        let sessions = import_blocking(&options, move || {
            Ok([("old", 1), ("new", 2)]
                .into_iter()
                .map(|(id, second)| {
                    let mut draft = Draft {
                        external_id: id.into(),
                        ..Draft::default()
                    };
                    push_message(
                        &mut draft.messages,
                        MessageRole::User,
                        line.clone(),
                        epoch(second),
                        Vec::new(),
                    );
                    draft.into_session("test", Path::new("/synthetic"))
                })
                .collect())
        })
        .await
        .unwrap();

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "test:new");
        let serialised = serde_json::to_string(&sessions).unwrap();
        assert!(!serialised.contains(&secret), "secret survived");
    }

    /// A session stamped `second` epoch seconds; `None` leaves it untimed.
    fn timed_session(id: &str, second: Option<i64>) -> Session {
        Draft {
            external_id: id.into(),
            started_at: second.and_then(epoch),
            ..Draft::default()
        }
        .into_session("test", Path::new("/synthetic"))
    }

    fn at(second: i64) -> Option<jiff::Timestamp> {
        jiff::Timestamp::from_second(second).ok()
    }

    #[tokio::test]
    async fn import_bounds_are_inclusive() {
        let options = ImportOptions {
            since: at(20),
            until: at(30),
            ..ImportOptions::default()
        };
        let sessions = import_blocking(&options, || {
            Ok(vec![
                timed_session("before", Some(10)),
                timed_session("low", Some(20)),
                timed_session("high", Some(30)),
                timed_session("after", Some(40)),
            ])
        })
        .await
        .unwrap();

        let ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["test:high", "test:low"]);
    }

    #[tokio::test]
    async fn import_bounds_keep_sessions_without_a_timestamp() {
        let options = ImportOptions {
            since: at(20),
            until: at(30),
            ..ImportOptions::default()
        };
        let sessions = import_blocking(&options, || {
            Ok(vec![
                timed_session("untimed", None),
                timed_session("after", Some(40)),
            ])
        })
        .await
        .unwrap();

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "test:untimed");
    }

    #[tokio::test]
    async fn import_bounds_since_after_until_keeps_only_untimed() {
        let options = ImportOptions {
            since: at(30),
            until: at(20),
            ..ImportOptions::default()
        };
        let sessions = import_blocking(&options, || {
            Ok(vec![
                timed_session("inside", Some(25)),
                timed_session("untimed", None),
            ])
        })
        .await
        .unwrap();

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "test:untimed");
    }
}
