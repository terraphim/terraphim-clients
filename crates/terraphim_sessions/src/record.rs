//! Session record contract (terraphim-clients#580).
//!
//! A session record log is an append-only sequence of [`SessionRecord`]s.
//! Each record carries either an ACP v2 `session/update` payload (the
//! transcript) or an [`EffectRecord`] (something the agent changed outside
//! the conversation, such as a file write). Records are identified by
//! `(session_id, sequence)` and fingerprinted by [`content_sha256`], so a
//! second append at an existing sequence is either a [`AppendOutcome::Duplicate`]
//! (same content) or a [`AppendOutcome::Conflict`] (different content), never
//! a silent drop.

use crate::model::SessionId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Schema version written into every record by this crate.
pub const SCHEMA_VERSION: u16 = 1;

/// One append-only record in a session log.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionRecord {
    /// Record schema version; [`SCHEMA_VERSION`] for records made here.
    pub schema_version: u16,
    /// Session the record belongs to.
    pub session_id: SessionId,
    /// 1-based, consecutive position in the session log.
    pub sequence: u64,
    /// Sequence of the record that opened the turn this record belongs to;
    /// `None` before the first user prompt.
    pub turn_sequence: Option<u64>,
    /// When the underlying event happened.
    pub recorded_at: jiff::Timestamp,
    /// Record content.
    pub body: RecordBody,
}

/// Content of a [`SessionRecord`].
///
/// Adjacently tagged (`{"kind": ..., "payload": ...}`) rather than internally
/// tagged: an ACP `tool_call` update carries its own `kind` field, which an
/// internally tagged enum would collide with.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum RecordBody {
    /// The `update` object of an ACP v2 `session/update` notification
    /// (`{"sessionUpdate": "agent_message_chunk", ...}`), redacted.
    Update(serde_json::Value),
    /// Something the agent changed outside the conversation.
    Effect(EffectRecord),
}

/// Something the agent changed outside the conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "effect", rename_all = "snake_case")]
pub enum EffectRecord {
    /// A tool call that wrote, created, moved or deleted a file. The
    /// producer records one only after the call's result reports success.
    FileWrite {
        /// Path written, relative to the session's working directory when it
        /// lies inside it.
        path: String,
        /// Id of the tool call that wrote the file.
        tool_call_id: String,
        /// Name of the tool that wrote the file (`Write`, `Edit`, `exec`, ...).
        tool_name: String,
        /// Hex SHA-256 of the file content after the write, when the tool
        /// input carries the whole file (Claude Code `Write`, an
        /// `apply_patch` `Add File`). `None` for partial edits, whose result
        /// cannot be derived from the session alone.
        after_sha256: Option<String>,
    },
    /// The agent created a commit.
    Commit {
        /// Commit id.
        commit: String,
    },
    /// The agent pushed a ref.
    Push {
        /// Full ref name.
        refname: String,
        /// Old object id.
        old: String,
        /// New object id.
        new: String,
        /// Path lease the push was made under, if any.
        lease_id: Option<String>,
    },
    /// The agent acquired a path lease.
    LeaseAcquired {
        /// Lease id.
        lease_id: String,
        /// Branch the lease covers.
        branch: String,
        /// Paths the lease covers.
        paths: Vec<String>,
    },
}

/// Result of appending a record to a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppendOutcome {
    /// The record was written and synced.
    Recorded,
    /// Same sequence, same content hash: nothing written.
    Duplicate,
    /// Same sequence, different content: nothing written, caller must stop.
    Conflict {
        /// Content hash of the record already at that sequence.
        existing_sha256: [u8; 32],
    },
}

/// Errors from the session record log.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    /// The appended sequence is not the next one (or an existing one).
    #[error("sequence gap: expected {expected}, got {got}")]
    SequenceGap {
        /// Next sequence the log accepts.
        expected: u64,
        /// Sequence that was offered.
        got: u64,
    },
    /// `create` found a log for this session already.
    #[error("session log already exists: {0}")]
    AlreadyExists(SessionId),
    /// The session id is empty.
    #[error("invalid session id: {0:?}")]
    InvalidSessionId(SessionId),
    /// A record names a different session from the log it is offered to.
    #[error("record for session {got} offered to the log of session {expected}")]
    SessionMismatch {
        /// Session of the log.
        expected: SessionId,
        /// Session named by the record.
        got: SessionId,
    },
    /// A stored line's content no longer matches its stored hash.
    #[error("tampered record at line {line} (sequence {sequence}): content hash mismatch")]
    Tampered {
        /// 1-based line number in the log file.
        line: usize,
        /// Sequence stored on that line.
        sequence: u64,
    },
    /// A stored line cannot be read as a record of this log.
    #[error("corrupt session log at line {line}: {reason}")]
    Corrupt {
        /// 1-based line number in the log file.
        line: usize,
        /// What is wrong with the line.
        reason: String,
    },
    /// An append failed and its rollback to the last verified length also
    /// failed, so the file may end in unverified bytes. Returned by that
    /// append and every later one on the same writer; reopen the log with
    /// `open` to verify it.
    #[error("session log writer unusable: {reason}")]
    Poisoned {
        /// The append error and the rollback error.
        reason: String,
    },
    /// Filesystem error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Serialisation error.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// SHA-256 over canonical JSON of `(session_id, sequence, turn_sequence, body)`.
///
/// Canonical JSON here means object keys sorted by byte order at every depth
/// and no insignificant whitespace, so the hash does not depend on how the
/// body was built or on serde_json's `preserve_order` feature. `recorded_at`
/// and `schema_version` are deliberately outside the hash: a record differing
/// only in those is a duplicate, not a conflict.
pub fn content_sha256(record: &SessionRecord) -> [u8; 32] {
    let body = serde_json::to_value(&record.body)
        .expect("RecordBody serialises: string keys and JSON values only");
    let hashed = serde_json::json!({
        "session_id": record.session_id,
        "sequence": record.sequence,
        "turn_sequence": record.turn_sequence,
        "body": body,
    });
    let mut canonical = String::new();
    write_canonical_json(&hashed, &mut canonical);
    Sha256::digest(canonical.as_bytes()).into()
}

/// Lower-case hex encoding of a SHA-256 digest.
pub fn sha256_hex(digest: &[u8; 32]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Lower-case hex SHA-256 of arbitrary bytes.
pub(crate) fn sha256_hex_of(bytes: &[u8]) -> String {
    sha256_hex(&Sha256::digest(bytes).into())
}

fn write_canonical_json(value: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match value {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (key, item)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical_json(item, out);
            }
            out.push('}');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_record(sequence: u64, body: serde_json::Value) -> SessionRecord {
        SessionRecord {
            schema_version: SCHEMA_VERSION,
            session_id: "s".to_string(),
            sequence,
            turn_sequence: Some(1),
            recorded_at: jiff::Timestamp::UNIX_EPOCH,
            body: RecordBody::Update(body),
        }
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_depth() {
        let value = serde_json::json!({"b": 1, "a": {"d": [true, null], "c": "x\"y"}});
        let mut out = String::new();
        write_canonical_json(&value, &mut out);
        assert_eq!(out, r#"{"a":{"c":"x\"y","d":[true,null]},"b":1}"#);
    }

    #[test]
    fn content_sha256_known_answer() {
        let record = update_record(
            1,
            serde_json::json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "DONE"}}),
        );
        // Canonical input, computed by hand from the documented rule:
        let canonical = concat!(
            r#"{"body":{"kind":"update","payload":{"content":{"text":"DONE","type":"text"},"#,
            r#""sessionUpdate":"agent_message_chunk"}},"sequence":1,"session_id":"s","turn_sequence":1}"#
        );
        assert_eq!(
            sha256_hex(&content_sha256(&record)),
            sha256_hex_of(canonical.as_bytes())
        );
        // Digest of that canonical input computed outside Rust
        // (`python3 hashlib.sha256`), so a change to the hashing rule is
        // caught even if the helper changes with it.
        assert_eq!(
            sha256_hex(&content_sha256(&record)),
            "944a7cb2d7f4bc3396242c09877f5a9cab984fd4e64fde80fa9f7b47d8c738a2"
        );
    }

    #[test]
    fn content_sha256_ignores_key_insertion_order() {
        let mut a = serde_json::Map::new();
        a.insert("sessionUpdate".into(), "agent_message_chunk".into());
        a.insert(
            "content".into(),
            serde_json::json!({"type": "text", "text": "hi"}),
        );
        let mut b = serde_json::Map::new();
        b.insert(
            "content".into(),
            serde_json::json!({"text": "hi", "type": "text"}),
        );
        b.insert("sessionUpdate".into(), "agent_message_chunk".into());
        assert_eq!(
            content_sha256(&update_record(1, a.into())),
            content_sha256(&update_record(1, b.into()))
        );
    }

    #[test]
    fn content_sha256_excludes_recorded_at_and_schema_version() {
        let a = update_record(1, serde_json::json!({"sessionUpdate": "plan"}));
        let mut b = a.clone();
        b.recorded_at = jiff::Timestamp::from_second(1_000).unwrap();
        b.schema_version = 2;
        assert_eq!(content_sha256(&a), content_sha256(&b));
    }

    #[test]
    fn content_sha256_covers_hashed_fields() {
        let base = update_record(1, serde_json::json!({"sessionUpdate": "plan"}));
        let mut other_session = base.clone();
        other_session.session_id = "t".into();
        let mut other_sequence = base.clone();
        other_sequence.sequence = 2;
        let mut other_turn = base.clone();
        other_turn.turn_sequence = None;
        let mut other_body = base.clone();
        other_body.body = RecordBody::Update(serde_json::json!({"sessionUpdate": "plans"}));
        for changed in [other_session, other_sequence, other_turn, other_body] {
            assert_ne!(content_sha256(&base), content_sha256(&changed));
        }
    }

    #[test]
    fn record_round_trips_through_json_for_every_body() {
        let bodies = [
            RecordBody::Update(
                serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "kind": "edit"}),
            ),
            RecordBody::Effect(EffectRecord::FileWrite {
                path: "a.rs".into(),
                tool_call_id: "t1".into(),
                tool_name: "Write".into(),
                after_sha256: None,
            }),
            RecordBody::Effect(EffectRecord::Commit {
                commit: "abc".into(),
            }),
            RecordBody::Effect(EffectRecord::Push {
                refname: "refs/heads/main".into(),
                old: "a".into(),
                new: "b".into(),
                lease_id: Some("l1".into()),
            }),
            RecordBody::Effect(EffectRecord::LeaseAcquired {
                lease_id: "l1".into(),
                branch: "main".into(),
                paths: vec!["src/".into()],
            }),
        ];
        for body in bodies {
            let mut record = update_record(3, serde_json::Value::Null);
            record.body = body;
            let text = serde_json::to_string(&record).unwrap();
            let back: SessionRecord = serde_json::from_str(&text).unwrap();
            assert_eq!(back, record);
        }
    }
}
