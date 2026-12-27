//! Codex CLI Session Connector
//!
//! Parses session logs from OpenAI Codex CLI (`~/.codex/`).
//!
//! ## Format
//!
//! Codex stores sessions as JSONL files in `~/.codex/sessions/YYYY/MM/DD/`.
//! Each file has the pattern `rollout-<timestamp>-<session_id>.jsonl`.
//!
//! Entry types:
//! - `session_meta`: Session metadata (id, cwd, git info)
//! - `response_item`: User/assistant messages; the agent's tool calls
//!   (`function_call`, `custom_tool_call`), which become `ToolUse` blocks
//!   keyed by the item's `call_id`; and their outputs
//!   (`function_call_output`, `custom_tool_call_output`), which become
//!   `ToolResult` blocks keyed by the same `call_id`
//!
//! ## Tool outcomes
//!
//! Codex output items carry no success flag, so the connector reads success
//! only from an output shape it has seen in a real session: the code-mode
//! `exec` output of Codex 0.172, an array whose first item is an
//! `input_text` beginning `Script completed\n`. That output gets exit code 0.
//! Every other output, including a script that did not complete, gets
//! [`TOOL_OUTCOME_UNKNOWN`]: the connector does not claim a failure it has
//! not seen reported, and does not claim a success either.
//!
//! A completed script shows that the `exec` call ran to its end, not that
//! every `tools.apply_patch` call inside it applied cleanly; Codex records
//! no per-call outcome inside the script.

use std::path::PathBuf;

use super::{ConnectorStatus, ImportOptions, ImportRecord, SessionConnector};
use crate::model::{Message, MessageRole, Session, SessionMetadata, TOOL_OUTCOME_UNKNOWN};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;

/// Codex CLI connector
#[derive(Debug, Default)]
pub struct CodexConnector;

/// Session metadata entry
#[derive(Debug, Clone, Deserialize)]
struct SessionMeta {
    id: String,
    timestamp: String,
    cwd: Option<String>,
    #[serde(default)]
    git: Option<GitInfo>,
    #[serde(default)]
    cli_version: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct GitInfo {
    #[serde(default)]
    commit_hash: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    repository_url: Option<String>,
}

/// Response item entry
#[derive(Debug, Clone, Deserialize)]
struct ResponseItem {
    role: String,
    #[serde(default)]
    content: Vec<ContentBlock>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentBlock {
    InputText {
        text: String,
    },
    OutputText {
        text: String,
    },
    Text {
        text: String,
    },
    #[serde(other)]
    Other,
}

/// A `function_call` (JSON `arguments`) or `custom_tool_call` (free-form
/// `input`) response item.
#[derive(Debug, Clone, Deserialize)]
struct ToolCallItem {
    call_id: String,
    name: String,
    #[serde(default)]
    input: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

impl ToolCallItem {
    fn into_tool_use(self) -> crate::model::ContentBlock {
        let input = match (self.input, self.arguments) {
            (Some(input), _) => serde_json::Value::String(input),
            (None, Some(arguments)) => {
                serde_json::from_str(&arguments).unwrap_or(serde_json::Value::String(arguments))
            }
            (None, None) => serde_json::Value::Null,
        };
        crate::model::ContentBlock::ToolUse {
            id: self.call_id,
            name: self.name,
            input,
        }
    }
}

/// A `function_call_output` or `custom_tool_call_output` response item.
#[derive(Debug, Clone, Deserialize)]
struct ToolOutputItem {
    call_id: String,
    #[serde(default)]
    output: serde_json::Value,
}

/// The text of a tool output: a string as is, the `text` of each item of an
/// array joined with newlines, and anything else as JSON.
fn output_text(output: &serde_json::Value) -> String {
    match output {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Exit code of a tool output, by the rule in the module documentation.
fn output_exit_code(output: &serde_json::Value) -> i32 {
    let first = output.as_array().and_then(|items| items.first());
    let completed_script = first.is_some_and(|item| {
        item.get("type").and_then(|t| t.as_str()) == Some("input_text")
            && item
                .get("text")
                .and_then(|t| t.as_str())
                .is_some_and(|text| text.starts_with("Script completed\n"))
    });
    if completed_script {
        0
    } else {
        TOOL_OUTCOME_UNKNOWN
    }
}

/// JSONL entry wrapper
#[derive(Debug, Clone, Deserialize)]
struct CodexEntry {
    timestamp: String,
    #[serde(rename = "type")]
    entry_type: String,
    payload: serde_json::Value,
}

#[async_trait]
impl SessionConnector for CodexConnector {
    fn source_id(&self) -> &str {
        "codex"
    }

    fn display_name(&self) -> &str {
        "OpenAI Codex CLI"
    }

    fn detect(&self) -> ConnectorStatus {
        if let Some(path) = self.default_path() {
            if path.exists() {
                let count = walkdir::WalkDir::new(&path)
                    .follow_links(false)
                    .into_iter()
                    .filter_map(|e| e.ok())
                    .filter(|e| e.path().extension().is_some_and(|ext| ext == "jsonl"))
                    .count();
                ConnectorStatus::Available {
                    path,
                    sessions_estimate: Some(count),
                }
            } else {
                ConnectorStatus::NotFound
            }
        } else {
            ConnectorStatus::NotFound
        }
    }

    fn default_path(&self) -> Option<PathBuf> {
        dirs::home_dir().map(|h| h.join(".codex").join("sessions"))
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
        let path = options
            .path
            .clone()
            .or_else(|| self.default_path())
            .ok_or_else(|| anyhow::anyhow!("No path specified and default not found"))?;

        let mut sessions = Vec::new();

        // Find all JSONL session files; a directory that cannot be walked is
        // a skipped source like any unreadable file.
        let mut parse_failures = 0_usize;
        let mut walk_errors = 0_usize;
        for entry in walkdir::WalkDir::new(&path).follow_links(false).into_iter() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    walk_errors += 1;
                    if let Some(path) = error.path() {
                        record.report_skipped_source(path.to_path_buf());
                    }
                    tracing::debug!("Failed to walk {}: {}", path.display(), error);
                    continue;
                }
            };
            if entry.path().extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }

            if let Some(limit) = options.limit
                && sessions.len() >= limit
            {
                break;
            }

            match self.parse_session_file(entry.path()).await {
                Ok(Some(session)) => sessions.push(session),
                Ok(None) => continue,
                Err(e) => {
                    parse_failures += 1;
                    record.report_skipped_source(entry.path().to_path_buf());
                    tracing::debug!("Failed to parse {:?}: {}", entry.path(), e);
                    continue;
                }
            }
        }

        if parse_failures > 0 {
            tracing::warn!("Skipped {parse_failures} unreadable Codex session file(s)");
        }
        if walk_errors > 0 {
            tracing::warn!("Skipped {walk_errors} unreadable Codex session path(s)");
        }

        crate::redaction::redact_sessions(&mut sessions);
        Ok(sessions)
    }
}

impl CodexConnector {
    async fn parse_session_file(&self, path: &std::path::Path) -> Result<Option<Session>> {
        self.parse_with_reasoning(path, false).await
    }

    pub(super) async fn parse_with_reasoning(
        &self,
        path: &std::path::Path,
        include_reasoning: bool,
    ) -> Result<Option<Session>> {
        let content = tokio::fs::read_to_string(path).await?;
        let mut session_meta: Option<SessionMeta> = None;
        let mut messages: Vec<Message> = Vec::new();
        let mut idx = 0;

        for line in content.lines() {
            if line.trim().is_empty() {
                continue;
            }

            let entry: CodexEntry = match serde_json::from_str(line) {
                Ok(e) => e,
                Err(_) => continue,
            };

            match entry.entry_type.as_str() {
                "session_meta" => {
                    if let Ok(meta) = serde_json::from_value::<SessionMeta>(entry.payload) {
                        session_meta = Some(meta);
                    }
                }
                "response_item"
                    if matches!(
                        entry.payload.get("type").and_then(|t| t.as_str()),
                        Some("function_call" | "custom_tool_call")
                    ) =>
                {
                    if let Ok(call) = serde_json::from_value::<ToolCallItem>(entry.payload) {
                        messages.push(Message {
                            idx,
                            role: MessageRole::Assistant,
                            author: None,
                            content: String::new(),
                            blocks: vec![call.into_tool_use()],
                            created_at: parse_timestamp(&entry.timestamp),
                            extra: serde_json::Value::Null,
                        });
                        idx += 1;
                    }
                }
                "response_item"
                    if matches!(
                        entry.payload.get("type").and_then(|t| t.as_str()),
                        Some("function_call_output" | "custom_tool_call_output")
                    ) =>
                {
                    if let Ok(output) = serde_json::from_value::<ToolOutputItem>(entry.payload) {
                        let content = output_text(&output.output);
                        messages.push(Message {
                            idx,
                            role: MessageRole::Tool,
                            author: None,
                            content: content.clone(),
                            blocks: vec![crate::model::ContentBlock::ToolResult {
                                tool_use_id: output.call_id,
                                content,
                                exit_code: output_exit_code(&output.output),
                            }],
                            created_at: parse_timestamp(&entry.timestamp),
                            extra: serde_json::Value::Null,
                        });
                        idx += 1;
                    }
                }
                "response_item" if include_reasoning && entry.payload["type"] == "reasoning" => {
                    let reasoning = entry.payload["summary"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|part| part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !reasoning.is_empty() {
                        let mut message = Message::text(idx, MessageRole::Assistant, "");
                        message.created_at = parse_timestamp(&entry.timestamp);
                        message.extra = serde_json::json!({"reasoning": reasoning});
                        messages.push(message);
                        idx += 1;
                    }
                }
                "response_item" => {
                    if let Ok(item) = serde_json::from_value::<ResponseItem>(entry.payload) {
                        // Extract text content
                        let content: String = item
                            .content
                            .iter()
                            .filter_map(|block| match block {
                                ContentBlock::InputText { text }
                                | ContentBlock::OutputText { text }
                                | ContentBlock::Text { text } => Some(text.clone()),
                                ContentBlock::Other => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n");

                        if !content.is_empty() {
                            let role = match item.role.as_str() {
                                "user" => MessageRole::User,
                                "assistant" => MessageRole::Assistant,
                                _ => MessageRole::Other,
                            };
                            messages.push(Message {
                                idx,
                                role,
                                author: None,
                                content: content.clone(),
                                blocks: vec![crate::model::ContentBlock::Text { text: content }],
                                created_at: parse_timestamp(&entry.timestamp),
                                extra: serde_json::Value::Null,
                            });
                            idx += 1;
                        }
                    }
                }
                _ => {}
            }
        }

        // Need at least metadata and one message
        let meta = match session_meta {
            Some(m) => m,
            None => return Ok(None),
        };

        if messages.is_empty() {
            return Ok(None);
        }

        let started_at = parse_timestamp(&meta.timestamp);
        let ended_at = messages.last().and_then(|m| m.created_at);

        let mut extra = serde_json::json!({
            "cwd": meta.cwd,
            "cli_version": meta.cli_version,
        });
        if let Some(git) = meta.git {
            extra["git"] = serde_json::json!({
                "commit_hash": git.commit_hash,
                "branch": git.branch,
                "repository_url": git.repository_url,
            });
        }

        Ok(Some(Session {
            id: format!("codex:{}", meta.id),
            source: "codex".to_string(),
            external_id: meta.id,
            title: meta.cwd.clone(),
            source_path: path.to_path_buf(),
            started_at,
            ended_at,
            messages,
            metadata: SessionMetadata::new(meta.cwd, None, vec!["codex".to_string()], extra),
        }))
    }
}

fn parse_timestamp(ts: &str) -> Option<jiff::Timestamp> {
    ts.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_connector_source_id() {
        let connector = CodexConnector;
        assert_eq!(connector.source_id(), "codex");
        assert_eq!(connector.display_name(), "OpenAI Codex CLI");
    }

    #[test]
    fn test_parse_session_entry() {
        let entry_json = r#"{"timestamp":"2025-11-13T16:26:27.512Z","type":"session_meta","payload":{"id":"test-id","timestamp":"2025-11-13T16:26:27.509Z","cwd":"/home/test","originator":"codex_cli_rs","cli_version":"0.46.0"}}"#;
        let entry: CodexEntry = serde_json::from_str(entry_json).unwrap();
        assert_eq!(entry.entry_type, "session_meta");
    }

    #[test]
    fn test_parse_response_item() {
        let item_json = r#"{"timestamp":"2025-11-13T16:28:21.445Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Hello world"}]}}"#;
        let entry: CodexEntry = serde_json::from_str(item_json).unwrap();
        assert_eq!(entry.entry_type, "response_item");

        let item: ResponseItem = serde_json::from_value(entry.payload).unwrap();
        assert_eq!(item.role, "user");
    }

    #[tokio::test]
    async fn test_parse_session_file() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("rollout-2025-11-13-test.jsonl");
        let content = [
            r#"{"timestamp":"2025-11-13T16:26:27.512Z","ordinal":0,"type":"session_meta","payload":{"session_id":"test-id","id":"test-id","timestamp":"2025-11-13T16:26:27.509Z","cwd":"/home/test","originator":"codex_cli_rs","cli_version":"0.46.0","source":"cli","history_mode":"paginated"}}"#,
            r#"{"timestamp":"2025-11-13T16:28:21.445Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Hello world"}]}}"#,
            r#"{"timestamp":"2025-11-13T16:28:21.445Z","ordinal":2,"type":"event_msg","payload":{"type":"task_started","turn_id":"rollout-3"}}"#,
            r#"{"timestamp":"2025-11-13T16:28:25.123Z","ordinal":3,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"text","text":"Hi there!"}]}}"#,
        ]
        .join("\n");
        tokio::fs::write(&file_path, content).await.unwrap();

        let connector = CodexConnector;
        let session = connector
            .parse_session_file(&file_path)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(session.external_id, "test-id");
        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[0].role, MessageRole::User);
        assert_eq!(session.messages[0].content, "Hello world");
        assert_eq!(session.messages[1].role, MessageRole::Assistant);
        assert_eq!(session.messages[1].content, "Hi there!");
        assert!(session.started_at.is_some());
    }

    #[tokio::test]
    async fn import_finds_nested_desktop_subagent_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("2026/12/23/subagents/thread-1");
        tokio::fs::create_dir_all(&nested).await.unwrap();
        let file_path = nested.join("rollout-subagent.jsonl");
        let content = [
            r#"{"timestamp":"2026-12-23T12:00:00Z","type":"session_meta","payload":{"id":"subagent-id","timestamp":"2026-12-23T12:00:00Z","cwd":"/repo"}}"#,
            r#"{"timestamp":"2026-12-23T12:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Investigate this"}]}}"#,
        ]
        .join("\n");
        tokio::fs::write(file_path, content).await.unwrap();

        let sessions = CodexConnector
            .import(&ImportOptions::default().with_path(dir.path().to_path_buf()))
            .await
            .unwrap();

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "codex:subagent-id");
    }

    #[tokio::test]
    async fn test_parse_tool_calls_and_output_text() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("rollout-tools.jsonl");
        let content = [
            r#"{"timestamp":"2026-12-02T14:09:57.706Z","type":"session_meta","payload":{"id":"t","timestamp":"2026-12-02T14:09:57.272Z","cwd":"/repo"}}"#,
            r#"{"timestamp":"2026-12-02T14:10:00.828Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"On it."}]}}"#,
            r#"{"timestamp":"2026-12-02T14:10:01.717Z","type":"response_item","payload":{"type":"custom_tool_call","id":"ctc_1","call_id":"call_a","name":"exec","input":"text(1);"}}"#,
            r#"{"timestamp":"2026-12-02T14:10:02.000Z","type":"response_item","payload":{"type":"function_call","id":"fc_1","call_id":"call_b","name":"apply_patch","arguments":"{\"input\":\"*** Begin Patch\"}"}}"#,
            r#"{"timestamp":"2026-12-02T14:10:02.637Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call_a","output":"ok"}}"#,
        ]
        .join("\n");
        tokio::fs::write(&file_path, content).await.unwrap();

        let session = CodexConnector
            .parse_session_file(&file_path)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.messages.len(), 4);
        assert_eq!(session.messages[0].content, "On it.");
        // An output shape the connector does not recognise has an unknown
        // outcome, not a success.
        assert_eq!(session.messages[3].role, MessageRole::Tool);
        assert!(matches!(
            &session.messages[3].blocks[..],
            [crate::model::ContentBlock::ToolResult { tool_use_id, content, exit_code }]
                if tool_use_id == "call_a" && content == "ok" && *exit_code == TOOL_OUTCOME_UNKNOWN
        ));
        let tool_uses: Vec<(String, String, serde_json::Value)> = session
            .messages
            .iter()
            .flat_map(|m| &m.blocks)
            .filter_map(|b| match b {
                crate::model::ContentBlock::ToolUse { id, name, input } => {
                    Some((id.clone(), name.clone(), input.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            tool_uses,
            vec![
                (
                    "call_a".into(),
                    "exec".into(),
                    serde_json::json!("text(1);")
                ),
                (
                    "call_b".into(),
                    "apply_patch".into(),
                    serde_json::json!({"input": "*** Begin Patch"})
                ),
            ]
        );
    }

    /// Only the recorded session's completed-script shape counts as success.
    #[test]
    fn output_exit_code_recognises_only_a_completed_script() {
        let recorded = serde_json::json!([
            {"type": "input_text", "text": "Script completed\nWall time 0.0 seconds\nOutput:\n"},
            {"type": "input_text", "text": "{}"}
        ]);
        assert_eq!(output_exit_code(&recorded), 0);
        assert_eq!(
            output_text(&recorded),
            "Script completed\nWall time 0.0 seconds\nOutput:\n\n{}"
        );
        for unknown in [
            serde_json::json!([{"type": "input_text", "text": "Script failed\n"}]),
            serde_json::json!("Script completed\nWall time 0.0 seconds\n"),
            serde_json::json!([{"type": "output_text", "text": "Script completed\n"}]),
            serde_json::json!([]),
            serde_json::Value::Null,
        ] {
            assert_eq!(
                output_exit_code(&unknown),
                TOOL_OUTCOME_UNKNOWN,
                "{unknown}"
            );
        }
    }

    #[tokio::test]
    async fn test_parse_session_file_no_meta() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("rollout-test.jsonl");
        let content = r#"{"timestamp":"2025-11-13T16:28:21.445Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Hello"}]}}"#;
        tokio::fs::write(&file_path, content).await.unwrap();

        let connector = CodexConnector;
        let result = connector.parse_session_file(&file_path).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_parse_session_file_empty_messages() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("rollout-test.jsonl");
        let content = r#"{"timestamp":"2025-11-13T16:26:27.512Z","type":"session_meta","payload":{"id":"test-id","timestamp":"2025-11-13T16:26:27.509Z","cwd":"/home/test"}}"#;
        tokio::fs::write(&file_path, content).await.unwrap();

        let connector = CodexConnector;
        let result = connector.parse_session_file(&file_path).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_import_with_limit() {
        let dir = tempfile::tempdir().unwrap();
        // Create multiple session files
        for i in 0..3 {
            let file_path = dir.path().join(format!("rollout-2025-11-13-{}.jsonl", i));
            let content = format!(
                "{{\"timestamp\":\"2025-11-13T16:26:27.512Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"sess{}\",\"timestamp\":\"2025-11-13T16:26:27.509Z\",\"cwd\":\"/home/test{}\"}}}}\n{{\"timestamp\":\"2025-11-13T16:28:21.445Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"Hello {}\"}}]}}}}",
                i, i, i
            );
            tokio::fs::write(&file_path, content).await.unwrap();
        }

        let connector = CodexConnector;
        let options = ImportOptions::default()
            .with_path(dir.path().to_path_buf())
            .with_limit(2);
        let sessions = connector.import(&options).await.unwrap();
        assert_eq!(sessions.len(), 2);
    }
}
