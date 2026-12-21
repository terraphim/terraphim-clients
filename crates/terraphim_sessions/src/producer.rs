//! Session record producer (terraphim-clients#580).
//!
//! Converts a [`Session`] already parsed by a connector (Claude Code native,
//! Codex) into [`SessionRecord`]s: message content and tool calls become ACP
//! v2 `session/update` payloads, and tool calls that write files and whose
//! result reports success also become [`EffectRecord::FileWrite`] effects
//! carrying the tool-call id.
//!
//! Update payloads follow the `SessionUpdate` shapes of
//! `agent-client-protocol-schema` 0.11.4 (`user_message_chunk`,
//! `agent_message_chunk`, `tool_call`, `tool_call_update`).
//!
//! The output is a pure function of the session, and each message only
//! produces records after those of earlier messages, so re-running the
//! producer on a session that has grown yields the earlier records unchanged
//! (same sequences, same content hashes) and appending them again is a
//! duplicate, not a conflict.

use crate::model::{ContentBlock, MessageRole, Session, TOOL_OUTCOME_UNKNOWN};
use crate::record::{EffectRecord, RecordBody, SCHEMA_VERSION, SessionRecord, sha256_hex_of};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

/// A file named as written by one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WrittenFile {
    path: String,
    after_sha256: Option<String>,
}

/// Converts a connector-parsed session into session records.
///
/// - A user message with text opens a turn; its first record's sequence is
///   the `turn_sequence` of every record up to the next turn.
/// - Text blocks become `user_message_chunk` or `agent_message_chunk`
///   updates. Text in system, tool or other-role messages, and image blocks,
///   have no ACP update form without a tool-call id and are not recorded.
/// - A tool use becomes a `tool_call` update. The files it names as written
///   (Claude Code `Write`, `Edit`, `MultiEdit` and `NotebookEdit`; Codex
///   `apply_patch`, and Codex 0.172 `exec` calls that invoke
///   `tools.apply_patch(...)`) are its `locations`.
/// - A tool result becomes a `tool_call_update` with status `completed` for
///   exit code 0, `failed` for another code, and no status for
///   [`TOOL_OUTCOME_UNKNOWN`].
/// - A `FileWrite` effect per written file follows the `tool_call_update` of
///   the first result for that call, and only when that result reports
///   success. A call whose result failed, has an unknown outcome or never
///   arrives yields no effect: its attempt is already recorded, with
///   `rawInput` and `locations`, in its `tool_call` update, and an effect
///   records only what the agent actually changed. Emitting the effect at
///   the result keeps the output prefix-stable while a call awaits its
///   result.
pub fn records_from_session(session: &Session) -> Vec<SessionRecord> {
    produce_records(session, false)
}

/// Project a reasoning-aware transcript into records for the separate ATIF ledger.
pub fn trajectory_records_from_session(session: &Session) -> Vec<SessionRecord> {
    produce_records(session, true)
}

fn produce_records(session: &Session, include_reasoning: bool) -> Vec<SessionRecord> {
    let root = session.metadata.project_path.as_deref().map(Path::new);
    let mut builder = Builder {
        session,
        records: Vec::new(),
        turn: None,
    };
    // Write calls awaiting their first result: id to (tool name, files).
    let mut awaiting: HashMap<String, (String, Vec<WrittenFile>)> = HashMap::new();
    for message in &session.messages {
        let recorded_at = message
            .created_at
            .or(session.started_at)
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
        let fallback;
        let blocks: &[ContentBlock] = if message.blocks.is_empty() && !message.content.is_empty() {
            fallback = [ContentBlock::Text {
                text: message.content.clone(),
            }];
            &fallback
        } else {
            &message.blocks
        };
        let opens_turn = message.role == MessageRole::User
            && blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if !text.is_empty()));
        if opens_turn {
            builder.turn = Some(builder.next_sequence());
        }
        if include_reasoning
            && message.role == MessageRole::Assistant
            && let Some(reasoning) = message.extra["reasoning"]
                .as_str()
                .filter(|text| !text.is_empty())
        {
            builder.push(
                recorded_at,
                RecordBody::Update(json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": reasoning},
                })),
            );
        }
        for block in blocks {
            match block {
                ContentBlock::Text { text } if !text.is_empty() => {
                    let kind = match message.role {
                        MessageRole::User => "user_message_chunk",
                        MessageRole::Assistant => "agent_message_chunk",
                        _ => continue,
                    };
                    builder.push(
                        recorded_at,
                        RecordBody::Update(json!({
                            "sessionUpdate": kind,
                            "content": {"type": "text", "text": text},
                        })),
                    );
                }
                ContentBlock::ToolUse { id, name, input } => {
                    let written: Vec<WrittenFile> = written_files(name, input)
                        .into_iter()
                        .map(|file| WrittenFile {
                            path: relative_to(&file.path, root),
                            ..file
                        })
                        .collect();
                    let mut update = json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": id,
                        "title": name,
                        "kind": tool_kind(name, !written.is_empty()),
                        "rawInput": input,
                    });
                    if !written.is_empty() {
                        update["locations"] = written
                            .iter()
                            .map(|file| json!({"path": file.path}))
                            .collect();
                    }
                    builder.push(recorded_at, RecordBody::Update(update));
                    if !written.is_empty() {
                        awaiting.insert(id.clone(), (name.clone(), written));
                    }
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    exit_code,
                } => {
                    let mut update = json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": tool_use_id,
                        "content": [{
                            "type": "content",
                            "content": {"type": "text", "text": content},
                        }],
                    });
                    match *exit_code {
                        0 => update["status"] = json!("completed"),
                        TOOL_OUTCOME_UNKNOWN => {}
                        _ => update["status"] = json!("failed"),
                    }
                    builder.push(recorded_at, RecordBody::Update(update));
                    let Some((name, written)) = awaiting.remove(tool_use_id.as_str()) else {
                        continue;
                    };
                    if *exit_code != 0 {
                        continue;
                    }
                    for file in written {
                        builder.push(
                            recorded_at,
                            RecordBody::Effect(EffectRecord::FileWrite {
                                path: file.path,
                                tool_call_id: tool_use_id.clone(),
                                tool_name: name.clone(),
                                after_sha256: file.after_sha256,
                            }),
                        );
                    }
                }
                ContentBlock::Text { .. } | ContentBlock::Image { .. } => {}
            }
        }
    }
    builder.records
}

/// Match recent successful writes to Git's exact staged paths.
pub fn writes_staged(
    records: &[SessionRecord],
    worktree: &Path,
    project_prefix: &Path,
    staged: &std::collections::HashSet<std::path::PathBuf>,
    since: jiff::Timestamp,
    now: jiff::Timestamp,
) -> bool {
    records.iter().any(|record| {
        let RecordBody::Effect(EffectRecord::FileWrite { path, .. }) = &record.body else {
            return false;
        };
        let Some(relative) = repo_relative_write(Path::new(path), worktree, project_prefix) else {
            return false;
        };
        if record.recorded_at < since || record.recorded_at > now || !staged.contains(&relative) {
            return false;
        }
        // A write through a symlink can target another worktree. For removed
        // files inspect the surviving ancestors.
        !worktree
            .join(relative)
            .ancestors()
            .take_while(|path| *path != worktree)
            .any(|path| {
                path.symlink_metadata()
                    .is_ok_and(|metadata| metadata.is_symlink())
            })
    })
}

pub(crate) fn repo_relative_write(
    path: &Path,
    worktree: &Path,
    project_prefix: &Path,
) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let relative = if path.is_absolute() {
        path.strip_prefix(worktree).ok()?.to_path_buf()
    } else {
        project_prefix.join(path)
    };
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(relative.components().collect())
}

struct Builder<'a> {
    session: &'a Session,
    records: Vec<SessionRecord>,
    turn: Option<u64>,
}

impl Builder<'_> {
    fn next_sequence(&self) -> u64 {
        self.records.len() as u64 + 1
    }

    fn push(&mut self, recorded_at: jiff::Timestamp, body: RecordBody) {
        self.records.push(SessionRecord {
            schema_version: SCHEMA_VERSION,
            session_id: self.session.id.clone(),
            sequence: self.next_sequence(),
            turn_sequence: self.turn,
            recorded_at,
            body,
        });
    }
}

/// ACP `ToolKind` for a tool call.
fn tool_kind(name: &str, writes: bool) -> &'static str {
    if writes {
        return "edit";
    }
    match name {
        "Read" => "read",
        "Grep" | "Glob" => "search",
        "Bash" | "exec" | "shell" => "execute",
        "WebFetch" => "fetch",
        _ => "other",
    }
}

/// Files a tool call writes, from its name and input.
fn written_files(name: &str, input: &Value) -> Vec<WrittenFile> {
    let str_field = |key: &str| input.get(key).and_then(Value::as_str);
    match name {
        "Write" => str_field("file_path")
            .map(|path| WrittenFile {
                path: path.to_string(),
                after_sha256: str_field("content").map(|c| sha256_hex_of(c.as_bytes())),
            })
            .into_iter()
            .collect(),
        "Edit" | "MultiEdit" => partial_write(str_field("file_path")),
        "NotebookEdit" => partial_write(str_field("notebook_path")),
        "apply_patch" => input
            .as_str()
            .or_else(|| str_field("input"))
            .or_else(|| str_field("patch"))
            .map(patch_files)
            .unwrap_or_default(),
        "exec" => input
            .as_str()
            .map(|code| {
                embedded_apply_patch_calls(code)
                    .iter()
                    .flat_map(|patch| patch_files(patch))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn partial_write(path: Option<&str>) -> Vec<WrittenFile> {
    path.map(|path| WrittenFile {
        path: path.to_string(),
        after_sha256: None,
    })
    .into_iter()
    .collect()
}

/// Patch texts passed to `tools.apply_patch("...")` in Codex code-mode
/// `exec` input. The argument is a JSON-compatible string literal; a literal
/// using JavaScript-only escapes is skipped with a warning.
fn embedded_apply_patch_calls(code: &str) -> Vec<String> {
    const CALL: &str = "tools.apply_patch(";
    let mut patches = Vec::new();
    let mut rest = code;
    while let Some(at) = rest.find(CALL) {
        rest = &rest[at + CALL.len()..];
        let literal = rest.trim_start();
        if !literal.starts_with('"') {
            continue;
        }
        match serde_json::Deserializer::from_str(literal)
            .into_iter::<String>()
            .next()
        {
            Some(Ok(patch)) => patches.push(patch),
            Some(Err(e)) => tracing::warn!("unreadable apply_patch argument in exec input: {e}"),
            None => {}
        }
    }
    patches
}

/// Files named by an `apply_patch` patch. `Add File` content is the `+`
/// lines joined with newlines plus a final newline, which is what
/// `apply_patch` writes; other operations leave the result unknown.
fn patch_files(patch: &str) -> Vec<WrittenFile> {
    let mut files: Vec<WrittenFile> = Vec::new();
    let mut added: Option<(String, Vec<&str>)> = None;
    let finish_add = |added: &mut Option<(String, Vec<&str>)>, files: &mut Vec<WrittenFile>| {
        if let Some((path, lines)) = added.take() {
            let mut content = lines.join("\n");
            content.push('\n');
            files.push(WrittenFile {
                path,
                after_sha256: Some(sha256_hex_of(content.as_bytes())),
            });
        }
    };
    for line in patch.lines() {
        if let Some((_, lines)) = added.as_mut()
            && let Some(content) = line.strip_prefix('+')
        {
            lines.push(content);
            continue;
        }
        finish_add(&mut added, &mut files);
        if let Some(path) = line.strip_prefix("*** Add File: ") {
            added = Some((path.trim().to_string(), Vec::new()));
        } else if let Some(path) = ["*** Update File: ", "*** Delete File: ", "*** Move to: "]
            .iter()
            .find_map(|header| line.strip_prefix(header))
        {
            files.push(WrittenFile {
                path: path.trim().to_string(),
                after_sha256: None,
            });
        }
    }
    finish_add(&mut added, &mut files);
    files
}

/// `path` relative to `root` when it lies inside it, with `/` separators;
/// otherwise unchanged.
fn relative_to(path: &str, root: Option<&Path>) -> String {
    root.and_then(|root| Path::new(path).strip_prefix(root).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .map(|relative| {
            relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_else(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Message, SessionMetadata};

    fn session(messages: Vec<Message>) -> Session {
        Session {
            id: "test:s1".into(),
            source: "test".into(),
            external_id: "s1".into(),
            title: None,
            source_path: "/nowhere".into(),
            started_at: None,
            ended_at: None,
            messages,
            metadata: SessionMetadata::new(Some("/repo".into()), None, vec![], Value::Null),
        }
    }

    fn tool_message(idx: usize, id: &str, name: &str, input: Value) -> Message {
        Message {
            idx,
            role: MessageRole::Assistant,
            author: None,
            content: String::new(),
            blocks: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
            created_at: None,
            extra: Value::Null,
        }
    }

    fn result_message(idx: usize, id: &str, exit_code: i32) -> Message {
        let mut message = Message::text(idx, MessageRole::Tool, "");
        message.blocks = vec![ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: "result".into(),
            exit_code,
        }];
        message
    }

    fn file_writes(records: &[SessionRecord]) -> Vec<(String, String, String)> {
        records
            .iter()
            .filter_map(|r| match &r.body {
                RecordBody::Effect(EffectRecord::FileWrite {
                    path,
                    tool_call_id,
                    tool_name,
                    ..
                }) => Some((path.clone(), tool_call_id.clone(), tool_name.clone())),
                _ => None,
            })
            .collect()
    }

    /// Veto: read-only tool calls, and an `exec` that never calls
    /// `apply_patch`, yield no effect even when they succeed; a write in the
    /// same session does.
    #[test]
    fn read_only_tool_calls_yield_no_effect() {
        let records = records_from_session(&session(vec![
            Message::text(0, MessageRole::User, "look around"),
            tool_message(1, "t-read", "Read", json!({"file_path": "/repo/a.rs"})),
            tool_message(
                2,
                "t-grep",
                "Grep",
                json!({"pattern": "x", "path": "/repo"}),
            ),
            tool_message(
                3,
                "t-bash",
                "Bash",
                json!({"command": "cat a.rs > /dev/null"}),
            ),
            tool_message(
                4,
                "t-exec",
                "exec",
                json!("text(await tools.exec_command(\"ls\"));"),
            ),
            tool_message(
                5,
                "t-write",
                "Write",
                json!({"file_path": "/repo/b.rs", "content": "x\n"}),
            ),
            result_message(6, "t-read", 0),
            result_message(7, "t-grep", 0),
            result_message(8, "t-bash", 0),
            result_message(9, "t-exec", 0),
            result_message(10, "t-write", 0),
        ]));
        assert_eq!(
            file_writes(&records),
            vec![(
                "b.rs".to_string(),
                "t-write".to_string(),
                "Write".to_string()
            )]
        );
    }

    #[test]
    fn records_are_sequenced_and_grouped_by_turn() {
        let records = records_from_session(&session(vec![
            Message::text(0, MessageRole::System, "ignored"),
            Message::text(1, MessageRole::User, "first"),
            tool_message(2, "t1", "Edit", json!({"file_path": "/repo/src/a.rs"})),
            result_message(3, "t1", 0),
            Message::text(4, MessageRole::User, "second"),
            Message::text(5, MessageRole::Assistant, "done"),
        ]));
        let summary: Vec<(u64, Option<u64>, String)> = records
            .iter()
            .map(|r| {
                let kind = match &r.body {
                    RecordBody::Update(u) => u["sessionUpdate"].as_str().unwrap().to_string(),
                    RecordBody::Effect(_) => "effect".to_string(),
                };
                (r.sequence, r.turn_sequence, kind)
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (1, Some(1), "user_message_chunk".into()),
                (2, Some(1), "tool_call".into()),
                (3, Some(1), "tool_call_update".into()),
                (4, Some(1), "effect".into()),
                (5, Some(5), "user_message_chunk".into()),
                (6, Some(5), "agent_message_chunk".into()),
            ]
        );
        let RecordBody::Update(update) = &records[2].body else {
            panic!("expected update")
        };
        assert_eq!(update["status"], "completed");
        let RecordBody::Update(call) = &records[1].body else {
            panic!("expected update")
        };
        assert_eq!(call["kind"], "edit");
        assert_eq!(call["locations"], json!([{"path": "src/a.rs"}]));
    }

    /// Veto: a write call whose result failed, whose outcome is unknown, or
    /// whose result never arrives yields no effect; only the call whose
    /// first result succeeded does, and a later repeated result adds none.
    #[test]
    fn only_a_successful_result_yields_an_effect() {
        let write = |idx, id: &str| {
            tool_message(
                idx,
                id,
                "Write",
                json!({"file_path": format!("/repo/{id}"), "content": "x\n"}),
            )
        };
        let records = records_from_session(&session(vec![
            Message::text(0, MessageRole::User, "go"),
            write(1, "failed"),
            result_message(2, "failed", 1),
            write(3, "unknown"),
            result_message(4, "unknown", TOOL_OUTCOME_UNKNOWN),
            write(5, "unanswered"),
            write(6, "succeeded"),
            result_message(7, "succeeded", 0),
            result_message(8, "succeeded", 0),
            result_message(9, "failed", 0),
        ]));
        assert_eq!(
            file_writes(&records),
            vec![(
                "succeeded".to_string(),
                "succeeded".to_string(),
                "Write".to_string()
            )]
        );
        let statuses: Vec<(String, Value)> = records
            .iter()
            .filter_map(|r| match &r.body {
                RecordBody::Update(u) if u["sessionUpdate"] == "tool_call_update" => Some((
                    u["toolCallId"].as_str().unwrap().to_string(),
                    u.get("status").cloned().unwrap_or(Value::Null),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            statuses,
            vec![
                ("failed".into(), json!("failed")),
                ("unknown".into(), Value::Null),
                ("succeeded".into(), json!("completed")),
                ("succeeded".into(), json!("completed")),
                ("failed".into(), json!("completed")),
            ]
        );
    }

    /// Snapshots taken before a write call, between the call and its result,
    /// and after the result are each a prefix of the next.
    #[test]
    fn producer_output_is_prefix_stable_when_a_session_grows() {
        let mut messages = vec![Message::text(0, MessageRole::User, "go")];
        let mut snapshots = vec![records_from_session(&session(messages.clone()))];
        messages.push(tool_message(
            1,
            "t1",
            "Write",
            json!({"file_path": "/repo/a", "content": "1\n"}),
        ));
        snapshots.push(records_from_session(&session(messages.clone())));
        messages.push(result_message(2, "t1", 0));
        messages.push(Message::text(3, MessageRole::Assistant, "done"));
        messages.push(Message::text(4, MessageRole::User, "again"));
        snapshots.push(records_from_session(&session(messages)));
        for pair in snapshots.windows(2) {
            let (before, after) = (&pair[0], &pair[1]);
            assert!(after.len() > before.len());
            assert_eq!(after[..before.len()], before[..]);
        }
        assert!(file_writes(&snapshots[1]).is_empty());
        assert_eq!(file_writes(&snapshots[2]).len(), 1);
    }

    #[test]
    fn patch_files_covers_every_operation() {
        let patch = "*** Begin Patch\n*** Add File: new.txt\n+a\n+b\n*** Update File: old.rs\n@@\n-x\n+y\n*** Move to: moved.rs\n*** Delete File: gone.md\n*** End Patch";
        assert_eq!(
            patch_files(patch),
            vec![
                WrittenFile {
                    path: "new.txt".into(),
                    after_sha256: Some(sha256_hex_of(b"a\nb\n")),
                },
                WrittenFile {
                    path: "old.rs".into(),
                    after_sha256: None
                },
                WrittenFile {
                    path: "moved.rs".into(),
                    after_sha256: None
                },
                WrittenFile {
                    path: "gone.md".into(),
                    after_sha256: None
                },
            ]
        );
    }

    #[test]
    fn apply_patch_input_shapes() {
        let patch = "*** Begin Patch\n*** Update File: a.rs\n@@\n-x\n+y\n*** End Patch";
        for input in [
            json!(patch),
            json!({"input": patch}),
            json!({"patch": patch}),
        ] {
            assert_eq!(written_files("apply_patch", &input).len(), 1, "{input}");
        }
        let exec = format!(
            "text(await tools.apply_patch({}));\ntext(await tools.apply_patch( {} ));",
            serde_json::to_string(patch).unwrap(),
            serde_json::to_string("*** Begin Patch\n*** Delete File: b.rs\n*** End Patch").unwrap()
        );
        let paths: Vec<String> = written_files("exec", &json!(exec))
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(paths, vec!["a.rs", "b.rs"]);
    }

    #[test]
    fn relative_to_strips_only_a_containing_root() {
        let root = Some(Path::new("/repo"));
        assert_eq!(relative_to("/repo/src/a.rs", root), "src/a.rs");
        assert_eq!(relative_to("/repository/a.rs", root), "/repository/a.rs");
        assert_eq!(relative_to("/repo", root), "/repo");
        assert_eq!(relative_to("greet.py", root), "greet.py");
        assert_eq!(relative_to("/repo/a.rs", None), "/repo/a.rs");
    }
}
