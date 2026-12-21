//! Property tests for the session record log (terraphim-clients#580):
//! appending identical records is idempotent, and any change to hashed
//! content at an existing sequence is a conflict that writes nothing.

use proptest::prelude::*;
use terraphim_sessions::record::{
    AppendOutcome, EffectRecord, RecordBody, SCHEMA_VERSION, SessionRecord, content_sha256,
};
use terraphim_sessions::record_log::FileRecordLog;

const SESSION: &str = "codex:prop";

/// Lower-case letters, digits and spaces cannot form any redacted secret
/// shape, so generated content and its mutations survive redaction
/// unchanged and the properties test the log, not the redactor.
const TEXT: &str = "[a-z0-9 ]{0,24}";

fn arb_body() -> impl Strategy<Value = RecordBody> {
    prop_oneof![
        TEXT.prop_map(|text| RecordBody::Update(serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text},
        }))),
        (TEXT, TEXT).prop_map(|(path, id)| RecordBody::Effect(EffectRecord::FileWrite {
            path,
            tool_call_id: id,
            tool_name: "Write".into(),
            after_sha256: None,
        })),
    ]
}

fn records(bodies: Vec<(RecordBody, bool)>) -> Vec<SessionRecord> {
    bodies
        .into_iter()
        .enumerate()
        .map(|(i, (body, in_turn))| SessionRecord {
            schema_version: SCHEMA_VERSION,
            session_id: SESSION.into(),
            sequence: i as u64 + 1,
            turn_sequence: in_turn.then_some(1),
            recorded_at: jiff::Timestamp::UNIX_EPOCH,
            body,
        })
        .collect()
}

#[derive(Debug, Clone)]
enum Mutation {
    /// Append a letter to the text or path.
    ExtendText(char),
    /// Flip whether the record belongs to a turn.
    ToggleTurn,
    /// Replace an update with an effect or the reverse.
    SwapKind,
}

fn arb_mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        proptest::char::range('a', 'z').prop_map(Mutation::ExtendText),
        Just(Mutation::ToggleTurn),
        Just(Mutation::SwapKind),
    ]
}

fn mutate(record: &SessionRecord, mutation: &Mutation) -> SessionRecord {
    let mut changed = record.clone();
    match mutation {
        Mutation::ExtendText(c) => match &mut changed.body {
            RecordBody::Update(update) => {
                let text = update["content"]["text"].as_str().unwrap().to_string();
                update["content"]["text"] = format!("{text}{c}").into();
            }
            RecordBody::Effect(EffectRecord::FileWrite { path, .. }) => path.push(*c),
            RecordBody::Effect(_) => unreachable!("only file writes are generated"),
        },
        Mutation::ToggleTurn => {
            changed.turn_sequence = match changed.turn_sequence {
                Some(_) => None,
                None => Some(1),
            }
        }
        Mutation::SwapKind => {
            changed.body = match &changed.body {
                RecordBody::Update(_) => RecordBody::Effect(EffectRecord::Commit {
                    commit: "0".repeat(40),
                }),
                RecordBody::Effect(_) => RecordBody::Update(serde_json::json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": ""},
                })),
            }
        }
    }
    changed
}

proptest! {
    // Every append syncs to disk; a modest case count keeps the suite fast.
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Appending the same list twice yields `Recorded` then `Duplicate` for
    /// each record, never `Conflict`, and the second pass writes nothing.
    #[test]
    fn append_is_idempotent_for_identical_records(
        bodies in proptest::collection::vec((arb_body(), any::<bool>()), 1..12)
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut log = FileRecordLog::create(dir.path(), &SESSION.to_string()).unwrap();
        let records = records(bodies);
        for record in &records {
            prop_assert_eq!(log.append(record.clone()).unwrap(), AppendOutcome::Recorded);
        }
        let before = std::fs::read(log.path()).unwrap();
        for record in &records {
            prop_assert_eq!(log.append(record.clone()).unwrap(), AppendOutcome::Duplicate);
        }
        prop_assert_eq!(std::fs::read(log.path()).unwrap(), before);
        prop_assert_eq!(log.records().unwrap(), records);
    }

    /// Any change to hashed content at an existing sequence is a `Conflict`
    /// naming the stored hash, and the file is unchanged.
    #[test]
    fn any_content_change_at_existing_sequence_conflicts(
        bodies in proptest::collection::vec((arb_body(), any::<bool>()), 1..12),
        pick in any::<prop::sample::Index>(),
        mutation in arb_mutation(),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut log = FileRecordLog::create(dir.path(), &SESSION.to_string()).unwrap();
        let records = records(bodies);
        for record in &records {
            log.append(record.clone()).unwrap();
        }
        let before = std::fs::read(log.path()).unwrap();
        let original = &records[pick.index(records.len())];
        let changed = mutate(original, &mutation);
        prop_assert_eq!(
            log.append(changed).unwrap(),
            AppendOutcome::Conflict { existing_sha256: content_sha256(original) }
        );
        prop_assert_eq!(std::fs::read(log.path()).unwrap(), before);
    }
}
