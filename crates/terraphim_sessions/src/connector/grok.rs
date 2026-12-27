//! Grok session connector: reads the CLI store and the agent-host daemon
//! store under `~/.grok`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;

use super::local_store::{self, Draft};
use super::{ConnectorStatus, ImportOptions, SessionConnector};
use crate::model::{MessageRole, Session};

const SOURCE: &str = "grok";

/// Grok connector.
#[derive(Debug, Default)]
pub struct GrokConnector {
    path: Option<PathBuf>,
}

impl GrokConnector {
    /// Read the store rooted at `path` instead of `~/.grok`.
    #[must_use]
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
        }
    }
}

fn defaults() -> Vec<PathBuf> {
    dirs::home_dir()
        .map(|home| home.join(".grok"))
        .into_iter()
        .collect()
}

#[async_trait]
impl SessionConnector for GrokConnector {
    fn source_id(&self) -> &str {
        SOURCE
    }

    fn display_name(&self) -> &str {
        "Grok"
    }

    fn detect(&self) -> ConnectorStatus {
        local_store::status(self.default_path())
    }

    fn default_path(&self) -> Option<PathBuf> {
        local_store::resolve(None, self.path.as_ref(), defaults)
    }

    async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        let Some(root) = local_store::resolve(options.path.as_ref(), self.path.as_ref(), defaults)
        else {
            return Ok(Vec::new());
        };
        local_store::import_blocking(options, move || Ok(read_store(&root))).await
    }
}

/// Each line that is valid JSON. A line cut off by a live writer is skipped.
fn json_lines(root: &Path, path: &Path) -> Vec<serde_json::Value> {
    local_store::read_regular_file(root, path)
        .unwrap_or_default()
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect()
}

fn text_at(value: &serde_json::Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(String::from)
}

fn directory_name(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(String::from)
}

/// `sessions/<encoded cwd>/<id>/{summary.json,chat_history.jsonl}`
fn read_cli_session(root: &Path, directory: &Path, encoded_cwd: &str) -> Option<Session> {
    let history = directory.join("chat_history.jsonl");
    let summary = local_store::read_json(root, &directory.join("summary.json")).unwrap_or_default();
    let mut draft = Draft {
        external_id: text_at(&summary["info"], "id").or_else(|| directory_name(directory))?,
        title: text_at(&summary, "generated_title")
            .or_else(|| text_at(&summary, "session_summary")),
        project_path: text_at(&summary["info"], "cwd")
            .or_else(|| Some(local_store::percent_decode(encoded_cwd))),
        model: text_at(&summary, "current_model_id"),
        started_at: text_at(&summary, "created_at")
            .and_then(|text| local_store::parse_timestamp(&text)),
        ended_at: text_at(&summary, "updated_at")
            .and_then(|text| local_store::parse_timestamp(&text)),
        ..Draft::default()
    };
    for line in json_lines(root, &history) {
        let content = local_store::content_text(&line["content"]);
        if content.trim().is_empty() {
            continue;
        }
        // Context that the harness injects is recorded as a user line.
        let role = if line.get("synthetic_reason").is_some() {
            MessageRole::System
        } else {
            MessageRole::from(line["type"].as_str().unwrap_or_default())
        };
        let tools = line["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|call| text_at(call, "name"))
            .collect();
        local_store::push_message(&mut draft.messages, role, content, None, tools);
    }
    (!draft.messages.is_empty()).then(|| draft.into_session(SOURCE, &history))
}

/// `agent-host-daemon/projects/*/agent-transcripts/<id>/<id>.jsonl`, with
/// details from `agent-host-daemon/sessions/<id>/meta.json`.
fn read_daemon_session(root: &Path, directory: &Path) -> Option<Session> {
    let id = directory_name(directory)?;
    let transcript = directory.join(format!("{id}.jsonl"));
    let meta = local_store::read_json(
        root,
        &root
            .join("agent-host-daemon/sessions")
            .join(&id)
            .join("meta.json"),
    )
    .unwrap_or_default();
    let mut draft = Draft {
        external_id: text_at(&meta, "sessionId").unwrap_or(id),
        title: text_at(&meta, "title"),
        project_path: meta["workspacePaths"][0].as_str().map(String::from),
        started_at: meta["createdAtMs"].as_i64().and_then(local_store::epoch),
        ended_at: meta["updatedAtMs"].as_i64().and_then(local_store::epoch),
        ..Draft::default()
    };
    for line in json_lines(root, &transcript) {
        let blocks = &line["message"]["content"];
        let content = local_store::content_text(blocks);
        if content.trim().is_empty() {
            continue;
        }
        local_store::push_message(
            &mut draft.messages,
            MessageRole::from(line["role"].as_str().unwrap_or_default()),
            content,
            None,
            local_store::tool_use_names(blocks),
        );
    }
    (!draft.messages.is_empty()).then(|| draft.into_session(SOURCE, &transcript))
}

/// Both stores, the CLI store taking precedence for a shared session ID.
fn read_store(root: &Path) -> Vec<Session> {
    let Ok(root) = std::fs::canonicalize(root) else {
        return Vec::new();
    };
    let root = root.as_path();
    let mut seen = HashSet::new();
    let mut sessions = Vec::new();
    for workspace in local_store::child_dirs(root, &root.join("sessions")) {
        let encoded_cwd = directory_name(&workspace).unwrap_or_default();
        sessions.extend(
            local_store::child_dirs(root, &workspace)
                .iter()
                .filter_map(|directory| read_cli_session(root, directory, &encoded_cwd))
                .filter(|session| seen.insert(session.id.clone())),
        );
    }
    let projects = root.join("agent-host-daemon/projects");
    for project in local_store::child_dirs(root, &projects) {
        sessions.extend(
            local_store::child_dirs(root, &project.join("agent-transcripts"))
                .iter()
                .filter_map(|directory| read_daemon_session(root, directory))
                .filter(|session| seen.insert(session.id.clone())),
        );
    }
    sessions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// Both layouts, with one session ID present in each.
    fn fixture(root: &Path) {
        let cli = root.join("sessions/%2Fmy%20work/aaa");
        write(
            &cli.join("summary.json"),
            r#"{"info":{"id":"aaa"},"session_summary":"Summary",
                "created_at":"2025-06-15T15:06:40Z","updated_at":"2025-06-15T15:06:41Z",
                "current_model_id":"model-x"}"#,
        );
        write(
            &cli.join("chat_history.jsonl"),
            concat!(
                r#"{"type":"user","content":[{"type":"text","text":"injected"}],"synthetic_reason":"r"}"#,
                "\n",
                r#"{"type":"user","content":[{"type":"text","text":"question"}]}"#,
                "\n{\"type\":\"assistant\",\"content\":\"cut off\n",
                r#"{"type":"assistant","content":"answer","tool_calls":[{"name":"shell"}]}"#,
                "\n",
                r#"{"type":"tool_result","content":"output"}"#,
            ),
        );
        // A session without a summary still imports.
        write(
            &root.join("sessions/%2Fmy%20work/bbb/chat_history.jsonl"),
            r#"{"type":"user","content":"no summary"}"#,
        );
        write(&root.join("sessions/%2Fmy%20work/prompt.lock"), "");

        let daemon = root.join("agent-host-daemon");
        write(
            &daemon.join("sessions/ccc/meta.json"),
            r#"{"sessionId":"ccc","title":"Daemon","createdAtMs":1750000000000,
                "updatedAtMs":1750000001000,"workspacePaths":["/daemon"]}"#,
        );
        for id in ["aaa", "ccc"] {
            write(
                &daemon.join(format!("projects/p/agent-transcripts/{id}/{id}.jsonl")),
                r#"{"role":"assistant","message":{"content":[{"type":"text","text":"daemon"},{"type":"tool_use","name":"edit"}]}}"#,
            );
        }
    }

    async fn import(root: &Path) -> Vec<Session> {
        let mut sessions = GrokConnector::with_path(root)
            .import(&ImportOptions::new())
            .await
            .unwrap();
        sessions.sort_by(|a, b| a.external_id.cmp(&b.external_id));
        sessions
    }

    #[tokio::test]
    async fn reads_both_stores_and_prefers_the_cli_store() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let sessions = import(dir.path()).await;

        let ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["grok:aaa", "grok:bbb", "grok:ccc"]);
        let got: Vec<_> = sessions[0]
            .messages
            .iter()
            .map(|m| (m.role.clone(), m.content.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (MessageRole::System, "injected"),
                (MessageRole::User, "question"),
                (MessageRole::Assistant, "answer"),
                (MessageRole::Tool, "output"),
            ]
        );
        assert_eq!(sessions[0].messages[2].extra["tools"][0], "shell");
        assert_eq!(
            sessions[0].metadata.project_path.as_deref(),
            Some("/my work")
        );
        assert_eq!(sessions[1].title.as_deref(), Some("no summary"));
        assert_eq!(sessions[2].title.as_deref(), Some("Daemon"));
        assert_eq!(sessions[2].messages[0].extra["tools"][0], "edit");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symbolic_links_are_not_followed() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        fixture(outside.path());
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("sessions/w");
        std::fs::create_dir_all(workspace.join("file-link")).unwrap();
        let target = outside.path().join("sessions/%2Fmy%20work/aaa");
        symlink(&target, workspace.join("directory-link")).unwrap();
        symlink(
            target.join("chat_history.jsonl"),
            workspace.join("file-link/chat_history.jsonl"),
        )
        .unwrap();

        assert!(import(dir.path()).await.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn linked_intermediate_directories_do_not_escape_the_root() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        fixture(outside.path());
        for linked in ["sessions", "agent-host-daemon"] {
            let dir = tempfile::tempdir().unwrap();
            symlink(outside.path().join(linked), dir.path().join(linked)).unwrap();
            assert!(import(dir.path()).await.is_empty(), "{linked}");
        }
        // A root that is itself a link is the user's own choice.
        let dir = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir.path().join("root")).unwrap();
        assert_eq!(import(&dir.path().join("root")).await.len(), 3);
    }

    #[tokio::test]
    async fn path_override_replaces_the_configured_store() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let empty = tempfile::tempdir().unwrap();
        let connector = GrokConnector::with_path(dir.path());
        let options = ImportOptions::new().with_path(empty.path().to_path_buf());
        assert!(connector.import(&options).await.unwrap().is_empty());
    }
}
