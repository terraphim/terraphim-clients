//! `producer_known_answer` (terraphim-clients#580): recorded real Claude Code
//! and Codex sessions, parsed by the existing connectors, yield the known
//! `FileWrite` effects with their tool-call ids, each confirmed by the
//! call's successful result, and survive a round trip through the durable
//! record log. Constructed records in the same shapes show that a failed,
//! unrecognised or missing result yields no `FileWrite`.
//!
//! The fixtures and how they were made are described in
//! `tests/fixtures/sessions/README.md`.

use sha2::{Digest, Sha256};
use std::path::PathBuf;
use terraphim_sessions::Session;
use terraphim_sessions::connector::{ImportOptions, NativeClaudeConnector, SessionConnector};
use terraphim_sessions::producer::records_from_session;
use terraphim_sessions::record::{AppendOutcome, EffectRecord, RecordBody, SessionRecord};
use terraphim_sessions::record_log::FileRecordLog;

/// What `apply_patch` and `Write` wrote in both recorded sessions.
const GREET_CONTENT: &str = "def greet(name):\n    return 'Hello, ' + name\n";

#[derive(Debug, PartialEq)]
struct Write {
    path: String,
    tool_call_id: String,
    tool_name: String,
    after_sha256: Option<String>,
    turn_sequence: Option<u64>,
}

fn fixture(name: &str, sha256: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sessions")
        .join(name);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        hex(&Sha256::digest(&bytes)),
        sha256,
        "{name} changed; the known answer no longer applies"
    );
    path
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

async fn import_one(connector: &dyn SessionConnector, path: PathBuf) -> Session {
    let mut sessions = connector
        .import(&ImportOptions::default().with_path(path))
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1);
    sessions.remove(0)
}

fn writes(records: &[SessionRecord]) -> Vec<Write> {
    records
        .iter()
        .filter_map(|r| match &r.body {
            RecordBody::Effect(EffectRecord::FileWrite {
                path,
                tool_call_id,
                tool_name,
                after_sha256,
            }) => Some(Write {
                path: path.clone(),
                tool_call_id: tool_call_id.clone(),
                tool_name: tool_name.clone(),
                after_sha256: after_sha256.clone(),
                turn_sequence: r.turn_sequence,
            }),
            _ => None,
        })
        .collect()
}

/// Each effect follows a `completed` `tool_call_update` with the same
/// tool-call id, which in turn follows that call's `edit` `tool_call`.
fn assert_effects_follow_their_confirmed_tool_calls(records: &[SessionRecord]) {
    for (i, record) in records.iter().enumerate() {
        if let RecordBody::Effect(EffectRecord::FileWrite { tool_call_id, .. }) = &record.body {
            let (at, result) = records[..i]
                .iter()
                .enumerate()
                .rev()
                .find_map(|(at, r)| match &r.body {
                    RecordBody::Update(u) if u["sessionUpdate"] == "tool_call_update" => {
                        Some((at, u))
                    }
                    _ => None,
                })
                .expect("effect without a preceding tool_call_update");
            assert_eq!(result["toolCallId"], tool_call_id.as_str());
            assert_eq!(result["status"], "completed");
            let call = records[..at]
                .iter()
                .find_map(|r| match &r.body {
                    RecordBody::Update(u)
                        if u["sessionUpdate"] == "tool_call"
                            && u["toolCallId"] == tool_call_id.as_str() =>
                    {
                        Some(u)
                    }
                    _ => None,
                })
                .expect("effect without its tool_call");
            assert_eq!(call["kind"], "edit");
        }
    }
}

/// Appends the records to a fresh log, reads them back, and appends them
/// again: every first append is `Recorded`, every second a `Duplicate`.
fn round_trip(records: &[SessionRecord]) -> Vec<SessionRecord> {
    let dir = tempfile::tempdir().unwrap();
    let session_id = records[0].session_id.clone();
    let mut log = FileRecordLog::create(dir.path(), &session_id).unwrap();
    for record in records {
        assert_eq!(log.append(record.clone()).unwrap(), AppendOutcome::Recorded);
    }
    drop(log);
    let mut log = FileRecordLog::open(dir.path(), &session_id).unwrap();
    for record in records {
        assert_eq!(
            log.append(record.clone()).unwrap(),
            AppendOutcome::Duplicate
        );
    }
    log.records().unwrap()
}

#[tokio::test]
async fn producer_known_answer_claude_code() {
    let path = fixture(
        "claude-code-write-edit.jsonl",
        "0cc02d010298a5bd1ce7e2eddb3e5358fcac7fdffe5981879cdc16ce33cc2ee6",
    );
    let session = import_one(&NativeClaudeConnector, path).await;
    assert_eq!(
        session.id,
        "claude-code-native:4308dea4-024a-4e5a-874b-1e95a8761906"
    );
    let records = records_from_session(&session);
    let expected = vec![
        Write {
            path: "hello.py".into(),
            tool_call_id: "toolu_01RUbEaWZH8Sr8V8SnNh7nw1".into(),
            tool_name: "Write".into(),
            after_sha256: Some(hex(&Sha256::digest(GREET_CONTENT))),
            turn_sequence: Some(1),
        },
        Write {
            path: "hello.py".into(),
            tool_call_id: "toolu_0167y1Jt8uCEVAPvD5zx4iNV".into(),
            tool_name: "Edit".into(),
            after_sha256: None,
            turn_sequence: Some(1),
        },
    ];
    assert_eq!(writes(&records), expected);
    assert_effects_follow_their_confirmed_tool_calls(&records);
    assert_eq!(
        tool_call_updates(&records),
        vec![
            (
                "toolu_01RUbEaWZH8Sr8V8SnNh7nw1".to_string(),
                Some("completed".to_string())
            ),
            (
                "toolu_0167y1Jt8uCEVAPvD5zx4iNV".to_string(),
                Some("completed".to_string())
            ),
        ]
    );
    assert_eq!(writes(&round_trip(&records)), expected);
}

#[cfg(feature = "codex-connector")]
#[tokio::test]
async fn producer_known_answer_codex() {
    use terraphim_sessions::connector::CodexConnector;

    let path = fixture(
        "codex-apply-patch.jsonl",
        "61f9c9c8475130bb8ec5b19acdf11b749a9a5d1d8b45a03d02a029e3d9529f70",
    );
    let session = import_one(&CodexConnector, path).await;
    assert_eq!(session.id, "codex:01a23717-2e77-7380-a9e0-c3972b5a0f5d");
    let records = records_from_session(&session);
    // The content hash is that of the `Add File` content in the patch the
    // `exec` call passes to `tools.apply_patch`.
    let expected = vec![Write {
        path: "greet.py".into(),
        tool_call_id: "call_2fa13a52a6ad4b48bee4680e124f1ef8".into(),
        tool_name: "exec".into(),
        after_sha256: Some(hex(&Sha256::digest(GREET_CONTENT))),
        turn_sequence: Some(1),
    }];
    assert_eq!(writes(&records), expected);
    assert_effects_follow_their_confirmed_tool_calls(&records);
    let kinds: Vec<&str> = records
        .iter()
        .map(|r| match &r.body {
            RecordBody::Update(u) => u["sessionUpdate"].as_str().unwrap(),
            RecordBody::Effect(_) => "effect",
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "user_message_chunk",
            "agent_message_chunk",
            "tool_call",
            "tool_call_update",
            "effect",
            "agent_message_chunk"
        ]
    );
    assert_eq!(writes(&round_trip(&records)), expected);
}

/// `(toolCallId, status)` of every `tool_call_update`, in order. A missing
/// status is reported as `None`.
fn tool_call_updates(records: &[SessionRecord]) -> Vec<(String, Option<String>)> {
    records
        .iter()
        .filter_map(|r| match &r.body {
            RecordBody::Update(u) if u["sessionUpdate"] == "tool_call_update" => Some((
                u["toolCallId"].as_str().unwrap().to_string(),
                u["status"].as_str().map(str::to_string),
            )),
            _ => None,
        })
        .collect()
}

/// Writes `lines` to a JSONL file in a fresh directory and imports it.
async fn import_lines(connector: &dyn SessionConnector, name: &str, lines: &[&str]) -> Session {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, lines.join("\n")).unwrap();
    import_one(connector, path).await
}

fn write_ids(records: &[SessionRecord]) -> Vec<String> {
    writes(records)
        .into_iter()
        .map(|w| w.tool_call_id)
        .collect()
}

/// Veto: a Claude Code `Write` whose `tool_result` has `is_error: true`, and
/// a `Write` with no result at all, yield no `FileWrite`; a `Write` whose
/// result (here in the array content form) has no `is_error` does. The
/// records are in the shape of the recorded session.
#[tokio::test]
async fn claude_code_failed_or_unanswered_write_yields_no_effect() {
    let head = r#"{"type":"user","sessionId":"veto-1","cwd":"/work/cc-repo","timestamp":"2026-12-02T14:10:46.021Z","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"Write three files."}}"#;
    let call = |id: &str, file: &str| {
        format!(
            r#"{{"type":"assistant","sessionId":"veto-1","cwd":"/work/cc-repo","timestamp":"2026-12-02T14:10:47.330Z","uuid":"a-{id}","parentUuid":"u1","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"{id}","name":"Write","input":{{"file_path":"/work/cc-repo/{file}","content":"x\n"}}}}]}}}}"#
        )
    };
    let failed = call("toolu_failed", "a.py");
    let failed_result = r#"{"type":"user","sessionId":"veto-1","cwd":"/work/cc-repo","timestamp":"2026-12-02T14:10:47.360Z","uuid":"r1","parentUuid":"a-toolu_failed","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_failed","content":"<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>","is_error":true}]}}"#;
    let unanswered = call("toolu_unanswered", "b.py");
    let succeeded = call("toolu_succeeded", "c.py");
    let succeeded_result = r#"{"type":"user","sessionId":"veto-1","cwd":"/work/cc-repo","timestamp":"2026-12-02T14:10:48.825Z","uuid":"r3","parentUuid":"a-toolu_succeeded","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_succeeded","content":[{"type":"text","text":"File created successfully at: /work/cc-repo/c.py"}]}]}}"#;
    let session = import_lines(
        &NativeClaudeConnector,
        "veto.jsonl",
        &[
            head,
            &failed,
            failed_result,
            &unanswered,
            &succeeded,
            succeeded_result,
        ],
    )
    .await;
    let records = records_from_session(&session);
    assert_eq!(write_ids(&records), vec!["toolu_succeeded"]);
    assert_eq!(
        tool_call_updates(&records),
        vec![
            ("toolu_failed".to_string(), Some("failed".to_string())),
            ("toolu_succeeded".to_string(), Some("completed".to_string())),
        ]
    );
}

/// Veto: a Codex `exec` edit whose output does not report a completed
/// script, an `apply_patch` call whose output shape the connector does not
/// recognise, and an `exec` edit with no output yield no `FileWrite`; the
/// `exec` edit with the recorded session's output shape does.
#[cfg(feature = "codex-connector")]
#[tokio::test]
async fn codex_failed_or_unanswered_edit_yields_no_effect() {
    use terraphim_sessions::connector::CodexConnector;

    let exec = |call_id: &str, file: &str| {
        format!(
            r#"{{"timestamp":"2026-12-02T14:10:01.717Z","type":"response_item","payload":{{"type":"custom_tool_call","id":"ctc_{call_id}","call_id":"{call_id}","name":"exec","input":"text(await tools.apply_patch(\"*** Begin Patch\\n*** Add File: {file}\\n+x\\n*** End Patch\"));\n","status":"completed"}}}}"#
        )
    };
    let output = |call_id: &str, first: &str| {
        format!(
            r#"{{"timestamp":"2026-12-02T14:10:02.637Z","type":"response_item","payload":{{"type":"custom_tool_call_output","call_id":"{call_id}","output":[{{"type":"input_text","text":"{first}"}},{{"type":"input_text","text":"{{}}"}}]}}}}"#
        )
    };
    let failed = exec("call_failed", "a.py");
    let failed_output = output(
        "call_failed",
        "Script failed\\nWall time 0.0 seconds\\nOutput:\\n",
    );
    let patch_call = r#"{"timestamp":"2026-12-02T14:10:03.000Z","type":"response_item","payload":{"type":"function_call","id":"fc_1","call_id":"call_patch","name":"apply_patch","arguments":"{\"input\":\"*** Begin Patch\\n*** Add File: b.py\\n+x\\n*** End Patch\"}"}}"#;
    let patch_output = r#"{"timestamp":"2026-12-02T14:10:03.500Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_patch","output":"Done."}}"#;
    let unanswered = exec("call_unanswered", "c.py");
    let succeeded = exec("call_succeeded", "d.py");
    let succeeded_output = output(
        "call_succeeded",
        "Script completed\\nWall time 0.0 seconds\\nOutput:\\n",
    );
    let session = import_lines(
        &CodexConnector,
        "rollout-veto.jsonl",
        &[
            r#"{"timestamp":"2026-12-02T14:09:57.706Z","type":"session_meta","payload":{"id":"veto-2","timestamp":"2026-12-02T14:09:57.272Z","cwd":"/work/codex-repo","cli_version":"0.172.0","originator":"codex_exec"}}"#,
            r#"{"timestamp":"2026-12-02T14:09:59.024Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Create four files."}]}}"#,
            &failed,
            &failed_output,
            patch_call,
            patch_output,
            &unanswered,
            &succeeded,
            &succeeded_output,
        ],
    )
    .await;
    let records = records_from_session(&session);
    assert_eq!(write_ids(&records), vec!["call_succeeded"]);
    assert_eq!(
        tool_call_updates(&records),
        vec![
            ("call_failed".to_string(), None),
            ("call_patch".to_string(), None),
            ("call_succeeded".to_string(), Some("completed".to_string())),
        ]
    );
}
