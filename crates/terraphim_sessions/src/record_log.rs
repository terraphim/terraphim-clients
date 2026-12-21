//! Durable, append-only session record log (terraphim-clients#580).
//!
//! One JSON Lines file per session. Each line stores a [`SessionRecord`]
//! together with its [`content_sha256`], so [`FileRecordLog::open`] can
//! detect a line edited after it was written. [`FileRecordLog::append`]
//! redacts the record body, hashes it, and only reports
//! [`AppendOutcome::Recorded`] after the line has been written and
//! `sync_data` has returned.
//!
//! A log is owned by one writer at a time; two `FileRecordLog` values open on
//! the same file do not see each other's appends.

use crate::model::SessionId;
use crate::record::{AppendOutcome, RecordError, SessionRecord, content_sha256, sha256_hex};
use crate::redaction::redact_record_body;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Append-only session record log backed by one file.
#[derive(Debug)]
pub struct FileRecordLog {
    path: PathBuf,
    file: File,
    session_id: SessionId,
    /// Content hash of the record at sequence `i + 1`.
    hashes: Vec<[u8; 32]>,
    /// File length after the last complete line.
    len: u64,
    /// Set when a failed append could not be rolled back to `len`; holds the
    /// append and rollback errors. A poisoned writer refuses every append.
    poisoned: Option<String>,
}

/// On-disk form of one line.
#[derive(Serialize, Deserialize)]
struct StoredLine {
    content_sha256: String,
    record: SessionRecord,
}

impl FileRecordLog {
    /// Creates a new, empty log for `session_id` under `dir` with
    /// `create_new`; refuses if a log for that session already exists.
    pub fn create(dir: &Path, session_id: &SessionId) -> Result<Self, RecordError> {
        let path = log_path(dir, session_id)?;
        std::fs::create_dir_all(dir)?;
        let file = match OpenOptions::new().append(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(RecordError::AlreadyExists(session_id.clone()));
            }
            Err(e) => return Err(e.into()),
        };
        sync_dir(dir)?;
        Ok(Self {
            path,
            file,
            session_id: session_id.clone(),
            hashes: Vec::new(),
            len: 0,
            poisoned: None,
        })
    }

    /// Opens an existing log and verifies every line: it must parse, belong
    /// to `session_id`, carry the next consecutive sequence, and match its
    /// stored content hash.
    pub fn open(dir: &Path, session_id: &SessionId) -> Result<Self, RecordError> {
        let path = log_path(dir, session_id)?;
        let text = std::fs::read_to_string(&path)?;
        let hashes = read_verified(&text, session_id)?
            .into_iter()
            .map(|(_, hash)| hash)
            .collect();
        let file = OpenOptions::new().append(true).open(&path)?;
        Ok(Self {
            path,
            file,
            session_id: session_id.clone(),
            hashes,
            len: text.len() as u64,
            poisoned: None,
        })
    }

    /// Redacts the record body, hashes the record and appends it.
    ///
    /// - The next sequence: written, synced with `sync_data`, `Recorded`.
    /// - An existing sequence with the same content hash: `Duplicate`,
    ///   nothing written.
    /// - An existing sequence with a different content hash: `Conflict`,
    ///   nothing written.
    /// - Any other sequence: `SequenceGap`.
    ///
    /// If the write or `sync_data` fails, the file is truncated back to its
    /// last verified length and that truncation is synced before the write
    /// error is returned as [`RecordError::Io`], so a later append never
    /// follows torn bytes. If the rollback itself fails, the writer is
    /// poisoned: this call and every later one returns
    /// [`RecordError::Poisoned`].
    pub fn append(&mut self, mut record: SessionRecord) -> Result<AppendOutcome, RecordError> {
        if let Some(reason) = &self.poisoned {
            return Err(RecordError::Poisoned {
                reason: reason.clone(),
            });
        }
        if record.session_id != self.session_id {
            return Err(RecordError::SessionMismatch {
                expected: self.session_id.clone(),
                got: record.session_id,
            });
        }
        redact_record_body(&mut record.body);
        let hash = content_sha256(&record);
        let expected = self.next_sequence();
        if (1..expected).contains(&record.sequence) {
            let existing = self.hashes[(record.sequence - 1) as usize];
            return Ok(if existing == hash {
                AppendOutcome::Duplicate
            } else {
                AppendOutcome::Conflict {
                    existing_sha256: existing,
                }
            });
        }
        if record.sequence != expected {
            return Err(RecordError::SequenceGap {
                expected,
                got: record.sequence,
            });
        }
        let mut line = serde_json::to_string(&StoredLine {
            content_sha256: sha256_hex(&hash),
            record,
        })?;
        line.push('\n');
        if let Err(e) = self
            .file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.sync_data())
        {
            // Drop a partly written line and make the truncation durable, so
            // the next append does not follow torn bytes.
            if let Err(rollback) = self
                .file
                .set_len(self.len)
                .and_then(|()| self.file.sync_data())
            {
                let reason = format!("append failed ({e}); rollback failed ({rollback})");
                self.poisoned = Some(reason.clone());
                return Err(RecordError::Poisoned { reason });
            }
            return Err(e.into());
        }
        self.len += line.len() as u64;
        self.hashes.push(hash);
        Ok(AppendOutcome::Recorded)
    }

    /// Reads every record back from disk, verifying each line as `open` does.
    pub fn records(&self) -> Result<Vec<SessionRecord>, RecordError> {
        let text = std::fs::read_to_string(&self.path)?;
        Ok(read_verified(&text, &self.session_id)?
            .into_iter()
            .map(|(record, _)| record)
            .collect())
    }

    /// Sequence the next `Recorded` append must carry.
    pub fn next_sequence(&self) -> u64 {
        self.hashes.len() as u64 + 1
    }

    /// Path of the log file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Swaps the writer's handle, so a test can make real writes fail.
    #[cfg(test)]
    fn replace_file(&mut self, file: File) {
        self.file = file;
    }
}

/// Path of the log for `session_id` under `dir`.
///
/// The file name percent-encodes every byte outside `[A-Za-z0-9_-]`, so
/// distinct ids map to distinct names and no id (`..`, `a/b`,
/// `claude-code-native:<uuid>`) can name a file outside `dir`.
pub fn log_path(dir: &Path, session_id: &SessionId) -> Result<PathBuf, RecordError> {
    if session_id.is_empty() {
        return Err(RecordError::InvalidSessionId(session_id.clone()));
    }
    let mut name = String::with_capacity(session_id.len() + 6);
    for byte in session_id.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            name.push(byte as char);
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    name.push_str(".jsonl");
    Ok(dir.join(name))
}

fn read_verified(
    text: &str,
    session_id: &SessionId,
) -> Result<Vec<(SessionRecord, [u8; 32])>, RecordError> {
    if !text.is_empty() && !text.ends_with('\n') {
        return Err(RecordError::Corrupt {
            line: text.lines().count(),
            reason: "last line is incomplete".into(),
        });
    }
    let mut out = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let stored: StoredLine = serde_json::from_str(raw).map_err(|e| RecordError::Corrupt {
            line,
            reason: e.to_string(),
        })?;
        let record = stored.record;
        if &record.session_id != session_id {
            return Err(RecordError::SessionMismatch {
                expected: session_id.clone(),
                got: record.session_id,
            });
        }
        if record.sequence != line as u64 {
            return Err(RecordError::Corrupt {
                line,
                reason: format!("sequence {} out of order", record.sequence),
            });
        }
        let hash = content_sha256(&record);
        if sha256_hex(&hash) != stored.content_sha256 {
            return Err(RecordError::Tampered {
                line,
                sequence: record.sequence,
            });
        }
        out.push((record, hash));
    }
    Ok(out)
}

/// Makes a new directory entry durable. Directories cannot be opened as
/// files on Windows, where `create_new` metadata is journalled anyway.
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{EffectRecord, RecordBody, SCHEMA_VERSION};

    const SESSION: &str = "claude-code-native:4308dea4-024a-4e5a-874b-1e95a8761906";

    fn record(sequence: u64, text: &str) -> SessionRecord {
        SessionRecord {
            schema_version: SCHEMA_VERSION,
            session_id: SESSION.to_string(),
            sequence,
            turn_sequence: Some(1),
            recorded_at: jiff::Timestamp::UNIX_EPOCH,
            body: RecordBody::Update(serde_json::json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
            })),
        }
    }

    fn new_log() -> (tempfile::TempDir, FileRecordLog) {
        let dir = tempfile::tempdir().unwrap();
        let log = FileRecordLog::create(dir.path(), &SESSION.to_string()).unwrap();
        (dir, log)
    }

    #[test]
    fn append_records_and_syncs() {
        let (dir, mut log) = new_log();
        assert_eq!(log.append(record(1, "a")).unwrap(), AppendOutcome::Recorded);
        let effect = SessionRecord {
            body: RecordBody::Effect(EffectRecord::FileWrite {
                path: "hello.py".into(),
                tool_call_id: "toolu_01RUbEaWZH8Sr8V8SnNh7nw1".into(),
                tool_name: "Write".into(),
                after_sha256: None,
            }),
            ..record(2, "")
        };
        assert_eq!(log.append(effect.clone()).unwrap(), AppendOutcome::Recorded);
        drop(log);

        let reopened = FileRecordLog::open(dir.path(), &SESSION.to_string()).unwrap();
        assert_eq!(reopened.next_sequence(), 3);
        assert_eq!(reopened.records().unwrap(), vec![record(1, "a"), effect]);
    }

    #[test]
    fn append_same_sequence_same_content_is_duplicate() {
        let (_dir, mut log) = new_log();
        log.append(record(1, "a")).unwrap();
        log.append(record(2, "b")).unwrap();
        let before = std::fs::read(log.path()).unwrap();
        // A different `recorded_at` is outside the hash: still a duplicate.
        let mut again = record(1, "a");
        again.recorded_at = jiff::Timestamp::from_second(60).unwrap();
        assert_eq!(log.append(again).unwrap(), AppendOutcome::Duplicate);
        assert_eq!(std::fs::read(log.path()).unwrap(), before);
        assert_eq!(log.next_sequence(), 3);
    }

    /// Veto: the case that id-only deduplication drops silently. The same
    /// sequence with different content must be a conflict and write nothing.
    #[test]
    fn append_same_sequence_different_content_is_conflict() {
        let (_dir, mut log) = new_log();
        log.append(record(1, "a")).unwrap();
        log.append(record(2, "b")).unwrap();
        let before = std::fs::read(log.path()).unwrap();
        let existing = content_sha256(&record(1, "a"));

        let outcome = log.append(record(1, "A")).unwrap();
        assert_eq!(
            outcome,
            AppendOutcome::Conflict {
                existing_sha256: existing
            }
        );
        assert_eq!(std::fs::read(log.path()).unwrap(), before);
        // Seeded good case in the same run: the identical record is not a conflict.
        assert_eq!(
            log.append(record(1, "a")).unwrap(),
            AppendOutcome::Duplicate
        );
        assert_eq!(log.records().unwrap(), vec![record(1, "a"), record(2, "b")]);
    }

    #[test]
    fn append_rejects_sequence_gap() {
        let (_dir, mut log) = new_log();
        let zero = log.append(record(0, "z")).unwrap_err();
        assert!(matches!(
            zero,
            RecordError::SequenceGap {
                expected: 1,
                got: 0
            }
        ));
        log.append(record(1, "a")).unwrap();
        let gap = log.append(record(3, "c")).unwrap_err();
        assert!(matches!(
            gap,
            RecordError::SequenceGap {
                expected: 2,
                got: 3
            }
        ));
        assert_eq!(log.records().unwrap().len(), 1);
    }

    #[test]
    fn append_rejects_record_of_another_session() {
        let (_dir, mut log) = new_log();
        let mut other = record(1, "a");
        other.session_id = "codex:other".into();
        assert!(matches!(
            log.append(other).unwrap_err(),
            RecordError::SessionMismatch { .. }
        ));
        assert_eq!(log.next_sequence(), 1);
    }

    #[test]
    fn create_refuses_existing_log() {
        let (dir, mut log) = new_log();
        log.append(record(1, "a")).unwrap();
        let before = std::fs::read(log.path()).unwrap();
        let err = FileRecordLog::create(dir.path(), &SESSION.to_string()).unwrap_err();
        assert!(matches!(err, RecordError::AlreadyExists(ref id) if id == SESSION));
        assert_eq!(std::fs::read(log.path()).unwrap(), before);
    }

    #[test]
    fn open_detects_tampered_line() {
        let (dir, mut log) = new_log();
        log.append(record(1, "a")).unwrap();
        log.append(record(2, "pay 10")).unwrap();
        let path = log.path().to_path_buf();
        drop(log);
        // Seeded good case: the untouched log opens.
        FileRecordLog::open(dir.path(), &SESSION.to_string()).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("pay 10", "pay 99")).unwrap();
        let err = FileRecordLog::open(dir.path(), &SESSION.to_string()).unwrap_err();
        assert!(
            matches!(
                err,
                RecordError::Tampered {
                    line: 2,
                    sequence: 2
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn open_rejects_torn_last_line_and_reordered_lines() {
        let (dir, mut log) = new_log();
        log.append(record(1, "a")).unwrap();
        log.append(record(2, "b")).unwrap();
        let path = log.path().to_path_buf();
        drop(log);
        let text = std::fs::read_to_string(&path).unwrap();

        std::fs::write(&path, &text[..text.len() - 5]).unwrap();
        assert!(matches!(
            FileRecordLog::open(dir.path(), &SESSION.to_string()).unwrap_err(),
            RecordError::Corrupt { line: 2, .. }
        ));

        let mut lines: Vec<&str> = text.lines().collect();
        lines.reverse();
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        assert!(matches!(
            FileRecordLog::open(dir.path(), &SESSION.to_string()).unwrap_err(),
            RecordError::Corrupt { line: 1, .. }
        ));
    }

    #[test]
    fn append_redacts_before_hashing_and_writing() {
        let (_dir, mut log) = new_log();
        let secret = format!("ghp_{}", "Q1w2E3r4T5".repeat(4).split_at(36).0);
        log.append(record(1, &format!("token {secret}"))).unwrap();
        let on_disk = std::fs::read_to_string(log.path()).unwrap();
        assert!(!on_disk.contains(&secret));
        // Re-offering the unredacted record is a duplicate of the redacted one.
        assert_eq!(
            log.append(record(1, &format!("token {secret}"))).unwrap(),
            AppendOutcome::Duplicate
        );
        assert_eq!(
            log.records().unwrap(),
            vec![record(1, "token [GITHUB_TOKEN_REDACTED]")]
        );
    }

    /// A failed append whose rollback also fails leaves unverified bytes
    /// possible at the end of the file, so the writer must refuse every later
    /// append, even once the file is writable again.
    #[test]
    fn append_after_failed_rollback_is_refused() {
        let (dir, mut log) = new_log();
        log.append(record(1, "a")).unwrap();
        let path = log.path().to_path_buf();
        // A read-only handle on the same real file: `write_all` and the
        // rollback's `set_len` both fail with a real OS error, and the
        // failing call already reports the writer as unusable.
        log.replace_file(File::open(&path).unwrap());
        assert!(matches!(
            log.append(record(2, "b")).unwrap_err(),
            RecordError::Poisoned { .. }
        ));
        // The failure clears: a writable handle is back in place.
        log.replace_file(OpenOptions::new().append(true).open(&path).unwrap());
        assert!(
            matches!(
                log.append(record(2, "b")),
                Err(RecordError::Poisoned { .. })
            ),
            "a writer whose rollback failed accepted another append"
        );
        assert_eq!(log.next_sequence(), 2);
        drop(log);
        // Seeded good case: the record written before the failure survives.
        let reopened = FileRecordLog::open(dir.path(), &SESSION.to_string()).unwrap();
        assert_eq!(reopened.records().unwrap(), vec![record(1, "a")]);
    }

    #[test]
    fn log_path_stays_inside_dir_and_is_injective() {
        let dir = Path::new("/logs");
        for id in ["..", "../x", "a/b", "a\\b", "claude-code-native:1", "%2F"] {
            let path = log_path(dir, &id.to_string()).unwrap();
            assert_eq!(path.parent(), Some(dir), "{id} escaped: {path:?}");
        }
        assert_ne!(
            log_path(dir, &"a:b".to_string()).unwrap(),
            log_path(dir, &"a%3Ab".to_string()).unwrap()
        );
        assert!(matches!(
            log_path(dir, &String::new()).unwrap_err(),
            RecordError::InvalidSessionId(_)
        ));
    }
}
