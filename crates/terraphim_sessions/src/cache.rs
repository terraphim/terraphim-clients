//! Persistent cache for imported coding-assistant sessions.

use crate::Session;
use crate::connector::{ConnectorRegistry, ConnectorStatus};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

/// Current on-disk session cache schema.
pub const SESSION_CACHE_SCHEMA_VERSION: u32 = 3;

const MAX_FINGERPRINT_DEPTH: usize = 12;
const AIDER_FINGERPRINT_DEPTH: usize = 8;
const PARSER_REDACTION_REVISION: &str = "sessions-parser-redaction-v7";
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Controls persistent cache use for one session operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionCachePolicy {
    /// Rebuild from connectors even when the cache is fresh.
    pub refresh: bool,
    /// Bypass both cache reading and writing.
    pub no_cache: bool,
}

/// Describes how sessions were made available to the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCacheOutcome {
    /// A valid, fresh cache was loaded.
    Hit,
    /// Connectors were imported and a cache write was attempted.
    Rebuilt,
    /// Connectors were imported without reading or writing a cache.
    Bypassed,
}

#[derive(Debug, Serialize, Deserialize)]
struct SessionCacheEnvelope {
    schema_version: u32,
    written_at: u64,
    source_fingerprint: String,
    sessions: Vec<Session>,
    /// Source paths the producing import could not consume. A cache hit is
    /// only served while every recorded path still has the metadata and
    /// readability captured at write time, so a skipped file that changes or
    /// becomes readable forces a re-import.
    #[serde(default)]
    skipped_sources: Vec<SkippedSource>,
}

/// The captured state of a source path the import could not consume.
#[derive(Debug, Serialize, Deserialize)]
struct SkippedSource {
    /// Lossy path: serialising a non-UTF-8 `PathBuf` would fail the write.
    path: String,
    /// File length at write time; `None` when `stat` failed.
    size: Option<u64>,
    /// Modification time in nanoseconds since the epoch, when known.
    modified_nanos: Option<u128>,
    /// Whether the path could be opened for reading at write time.
    readable: bool,
}

impl SkippedSource {
    fn capture(path: &Path) -> Self {
        let metadata = fs::metadata(path).ok();
        Self {
            path: path.to_string_lossy().into_owned(),
            size: metadata.as_ref().map(fs::Metadata::len),
            modified_nanos: metadata
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos()),
            readable: is_readable(path, metadata.as_ref()),
        }
    }

    /// Whether the path still matches the state captured at write time.
    fn unchanged(&self) -> bool {
        let path = Path::new(&self.path);
        let metadata = fs::metadata(path).ok();
        let size = metadata.as_ref().map(fs::Metadata::len);
        let modified_nanos = metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos());
        size == self.size
            && modified_nanos == self.modified_nanos
            && is_readable(path, metadata.as_ref()) == self.readable
    }
}

/// Probe whether a path can actually be opened for reading, so a
/// permission change without a metadata change still invalidates.
fn is_readable(path: &Path, metadata: Option<&fs::Metadata>) -> bool {
    match metadata {
        Some(metadata) if metadata.is_dir() => fs::read_dir(path).is_ok(),
        _ => fs::File::open(path).is_ok(),
    }
}

pub(crate) enum CacheRead {
    Hit {
        sessions: Vec<Session>,
        /// Sources the producing import could not consume; still unchanged.
        skipped_sources: usize,
    },
    Miss(Option<String>),
}

pub(crate) fn read_cache(path: &Path, fingerprint: &str) -> CacheRead {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CacheRead::Miss(None);
        }
        Err(error) => return CacheRead::Miss(Some(format!("read failed: {error}"))),
    };

    let envelope: SessionCacheEnvelope = match serde_json::from_slice(&data) {
        Ok(envelope) => envelope,
        Err(error) => return CacheRead::Miss(Some(format!("invalid JSON: {error}"))),
    };
    if envelope.schema_version != SESSION_CACHE_SCHEMA_VERSION {
        return CacheRead::Miss(Some(format!(
            "schema version {} is not supported",
            envelope.schema_version
        )));
    }
    if envelope.source_fingerprint != fingerprint {
        tracing::debug!("Session cache source fingerprint changed; rebuilding");
        return CacheRead::Miss(None);
    }
    if envelope.skipped_sources.iter().any(|s| !s.unchanged()) {
        tracing::debug!("Session cache skipped source changed; rebuilding");
        return CacheRead::Miss(None);
    }
    CacheRead::Hit {
        sessions: envelope.sessions,
        skipped_sources: envelope.skipped_sources.len(),
    }
}

pub(crate) fn write_cache(
    path: &Path,
    fingerprint: &str,
    sessions: &[Session],
    skipped_sources: &[PathBuf],
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("could not create cache directory {}", parent.display()))?;

    let envelope = SessionCacheEnvelope {
        schema_version: SESSION_CACHE_SCHEMA_VERSION,
        written_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        source_fingerprint: fingerprint.to_string(),
        sessions: sessions.to_vec(),
        skipped_sources: skipped_sources
            .iter()
            .map(|path| SkippedSource::capture(path))
            .collect(),
    };
    let temporary_path = temporary_path(path);
    let result = write_and_rename(&temporary_path, path, &envelope);
    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    result
}

fn write_and_rename(
    temporary_path: &Path,
    destination: &Path,
    envelope: &SessionCacheEnvelope,
) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options
        .open(temporary_path)
        .with_context(|| format!("could not create {}", temporary_path.display()))?;

    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .with_context(|| format!("could not secure {}", temporary_path.display()))?;

    let mut writer = BufWriter::new(file);
    serde_json::to_writer(&mut writer, envelope).context("could not serialise session cache")?;
    writer.flush().context("could not flush session cache")?;
    writer
        .get_ref()
        .sync_all()
        .context("could not synchronise session cache")?;
    drop(writer);
    fs::rename(temporary_path, destination)
        .with_context(|| format!("could not replace session cache {}", destination.display()))?;

    #[cfg(unix)]
    fs::set_permissions(destination, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("could not secure {}", destination.display()))?;
    Ok(())
}

fn temporary_path(destination: &Path) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("sessions.json");
    destination.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        counter
    ))
}

pub(crate) fn source_fingerprint(registry: &ConnectorRegistry) -> String {
    source_fingerprint_with_revision(registry, PARSER_REDACTION_REVISION)
}

fn source_fingerprint_with_revision(registry: &ConnectorRegistry, revision: &str) -> String {
    let mut sources: Vec<_> = registry
        .connectors()
        .iter()
        .map(|connector| {
            (
                connector.source_id().to_string(),
                connector.detect(),
                connector.fingerprint_paths(),
            )
        })
        .collect();
    sources.sort_by(|left, right| left.0.cmp(&right.0));

    let mut hasher = Sha256::new();
    hash_field(&mut hasher, env!("CARGO_PKG_VERSION").as_bytes());
    hash_field(&mut hasher, revision.as_bytes());
    for (source_id, status, mut paths) in sources {
        hash_field(&mut hasher, source_id.as_bytes());
        match status {
            ConnectorStatus::Available { path, .. } => {
                hasher.update(b"available");
                paths.push(path);
                paths.sort();
                paths.dedup();
                hash_field(&mut hasher, &(paths.len() as u64).to_le_bytes());
                for path in paths {
                    fingerprint_root(&mut hasher, &source_id, &path);
                }
            }
            ConnectorStatus::NotFound => hasher.update(b"not-found"),
            ConnectorStatus::Error(_) => hasher.update(b"error"),
        }
    }
    format!("{:x}", hasher.finalize())
}

fn fingerprint_root(hasher: &mut Sha256, source_id: &str, root: &Path) {
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // The Aider root is the current project directory, so it is part of the
    // source identity: two projects whose history files share size and mtime
    // must not share a cached result.
    hash_field(hasher, canonical_root.to_string_lossy().as_bytes());

    let mut files = Vec::new();
    let maximum_depth = if source_id == "aider" {
        AIDER_FINGERPRINT_DEPTH
    } else {
        MAX_FINGERPRINT_DEPTH
    };
    for entry in walkdir::WalkDir::new(&canonical_root)
        .follow_links(false)
        .max_depth(maximum_depth)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            // Never skip the root itself: a project directory legitimately
            // named "target" or ".venv" must still be fingerprinted.
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !should_skip_directory(source_id, entry.path())
        })
        .filter_map(std::result::Result::ok)
    {
        // The importers follow file symlinks (aider excepted, whose own walk
        // requires `is_file`), so the fingerprint hashes the link TARGET's
        // metadata through `fs::metadata`. Broken links and loops resolve to
        // an error and are recorded as absent rather than skipped.
        let is_source_entry =
            entry.file_type().is_file() || (entry.file_type().is_symlink() && source_id != "aider");
        if !is_source_entry || !is_session_source_file(source_id, entry.path()) {
            continue;
        }
        files.push(entry.into_path());
    }

    let database_files: Vec<_> = files
        .iter()
        .filter(|path| is_database_file(path))
        .cloned()
        .collect();
    for database in database_files {
        // `-shm` is deliberately absent: a read-only open of a WAL database
        // still updates the shared-memory file, which would invalidate the
        // cache on every hit.
        for suffix in ["-wal", "-journal"] {
            files.push(PathBuf::from(format!("{}{}", database.display(), suffix)));
        }
    }
    files.sort();
    files.dedup();

    let mut total_size = 0_u64;
    let mut maximum_modified = 0_u128;
    for path in &files {
        let metadata = fs::metadata(path).ok();
        hasher.update([u8::from(metadata.is_some())]);
        let Some(metadata) = metadata else { continue };
        let size = metadata.len();
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos());
        total_size = total_size.saturating_add(size);
        maximum_modified = maximum_modified.max(modified);
        let relative = path.strip_prefix(&canonical_root).unwrap_or(path);
        hash_field(hasher, relative.to_string_lossy().as_bytes());
        hasher.update(size.to_le_bytes());
        hasher.update(modified.to_le_bytes());
    }
    hasher.update((files.len() as u64).to_le_bytes());
    hasher.update(total_size.to_le_bytes());
    hasher.update(maximum_modified.to_le_bytes());
}

fn is_session_source_file(source_id: &str, path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    match source_id {
        "aider" => return name == ".aider.chat.history.md",
        "cursor" => return name == "state.vscdb",
        "opencode" => return name == "opencode.db" || name == "prompt-history.jsonl",
        "codex" | "claude-code" | "claude-code-native" => {
            return path
                .extension()
                .is_some_and(|extension| extension == "jsonl");
        }
        _ => {}
    }
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "json" | "jsonl" | "db" | "sqlite"
            )
        })
}

fn is_database_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == "state.vscdb" || name == "opencode.db")
        || path
            .extension()
            .is_some_and(|extension| matches!(extension.to_str(), Some("db" | "sqlite")))
}

fn should_skip_directory(source_id: &str, path: &Path) -> bool {
    source_id == "aider"
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                matches!(
                    name,
                    ".git" | ".hg" | ".svn" | "target" | "node_modules" | ".venv" | "venv"
                )
            })
}

/// Redact a session slice for both the persistent cache and the in-memory
/// representation produced by a cold import.
///
/// The session-level identity keys (`id`, `external_id`, `source`,
/// `source_path`) are never rewritten: `replace_sessions` keys the in-memory
/// map by `id`, deduplication reads `external_id`/`source`, and `source_path`
/// must remain a usable locator rather than a redacted non-existent path.
/// Nested `id` fields (for example `tool_use` block ids) are still redacted
/// because only the top-level keys are excluded.
pub(crate) fn redacted_for_persistence(sessions: &[Session]) -> Result<Vec<Session>> {
    let mut value =
        serde_json::to_value(sessions).context("could not prepare sessions for persistence")?;
    if let serde_json::Value::Array(items) = &mut value {
        for item in items {
            let serde_json::Value::Object(map) = item else {
                continue;
            };
            for (key, child) in map.iter_mut() {
                if matches!(
                    key.as_str(),
                    "id" | "external_id" | "source" | "source_path"
                ) {
                    continue;
                }
                crate::redaction::redact_json_value(child);
                crate::redaction::redact_json_keys(child);
            }
        }
    }
    serde_json::from_value(value).context("could not restore redacted sessions")
}

fn hash_field(hasher: &mut Sha256, field: &[u8]) {
    hasher.update((field.len() as u64).to_le_bytes());
    hasher.update(field);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContentBlock, Message, MessageRole};

    fn sample_session() -> Session {
        Session {
            id: "cache-test".to_string(),
            source: "test".to_string(),
            external_id: "external".to_string(),
            title: None,
            source_path: PathBuf::from("source.jsonl"),
            started_at: None,
            ended_at: None,
            messages: Vec::new(),
            metadata: crate::SessionMetadata::default(),
        }
    }

    #[test]
    fn parser_redaction_revision_is_v7() {
        assert_eq!(PARSER_REDACTION_REVISION, "sessions-parser-redaction-v7");
        assert_ne!(PARSER_REDACTION_REVISION, "sessions-parser-redaction-v6");
    }

    #[test]
    fn v6_cache_fingerprint_is_not_reused_by_v7() {
        let registry = ConnectorRegistry::new();
        let v6 = source_fingerprint_with_revision(&registry, "sessions-parser-redaction-v6");
        let v7 = source_fingerprint(&registry);
        assert_ne!(v6, v7);

        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("sessions.json");
        write_cache(&path, &v6, &[sample_session()], &[]).expect("v6 cache write");
        assert!(matches!(read_cache(&path, &v7), CacheRead::Miss(None)));
    }

    #[test]
    fn atomic_write_leaves_valid_cache_and_no_temporary_file() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("sessions.json");
        write_cache(&path, "fingerprint", &[sample_session()], &[]).expect("cache write");

        let sessions = match read_cache(&path, "fingerprint") {
            CacheRead::Hit { sessions, .. } => sessions,
            CacheRead::Miss(_) => Vec::new(),
        };
        assert_eq!(sessions.len(), 1);
        let names: Vec<_> = fs::read_dir(directory.path())
            .expect("read cache directory")
            .map(|entry| entry.expect("directory entry").file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("sessions.json")]);
    }

    #[cfg(unix)]
    #[test]
    fn cache_file_permissions_are_private() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("sessions.json");
        write_cache(&path, "fingerprint", &[sample_session()], &[]).expect("cache write");
        let mode = fs::metadata(path)
            .expect("cache metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn corrupt_legacy_and_version_mismatched_caches_are_rejected() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("sessions.json");
        for contents in [
            "{\"schema_version\":",
            "[]",
            "{\"schema_version\":99,\"written_at\":0,\"source_fingerprint\":\"fingerprint\",\"sessions\":[]}",
        ] {
            fs::write(&path, contents).expect("write invalid cache");
            assert!(matches!(
                read_cache(&path, "fingerprint"),
                CacheRead::Miss(Some(_))
            ));
        }
    }

    #[test]
    fn changed_fingerprint_is_a_silent_stale_miss() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("sessions.json");
        write_cache(&path, "old", &[sample_session()], &[]).expect("cache write");
        assert!(matches!(read_cache(&path, "new"), CacheRead::Miss(None)));
    }

    #[test]
    fn failed_write_removes_temporary_file() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let destination = directory.path().join("destination-directory");
        fs::create_dir(&destination).expect("destination directory");
        assert!(write_cache(&destination, "fingerprint", &[sample_session()], &[]).is_err());
        assert!(
            fs::read_dir(directory.path())
                .expect("read directory")
                .all(|entry| !entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp"))
        );
    }

    #[test]
    fn persistence_boundary_redacts_every_string_leaf() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("sessions.json");
        let sentinel = format!("ghp_{}", "S".repeat(36));
        let mut session = sample_session();
        session.title = Some(sentinel.clone());
        session.messages.push(Message {
            idx: 0,
            role: MessageRole::Assistant,
            author: Some(sentinel.clone()),
            content: "tool call".into(),
            blocks: vec![ContentBlock::ToolUse {
                id: "call".into(),
                name: "shell".into(),
                input: serde_json::json!({"nested": [sentinel.clone()]}),
            }],
            created_at: None,
            extra: serde_json::Value::Null,
        });

        let sessions = redacted_for_persistence(&[session]).expect("redaction");
        write_cache(&path, "fingerprint", &sessions, &[]).expect("cache write");
        let persisted = fs::read_to_string(path).expect("cache contents");
        assert!(!persisted.contains(&sentinel));
        assert!(persisted.contains("GITHUB_TOKEN_REDACTED"));
    }

    #[test]
    fn persistence_redaction_never_rewrites_identity_fields() {
        let sentinel = format!("sk-{}", "K".repeat(30));
        let mut session = sample_session();
        session.id = sentinel.clone();
        session.external_id = sentinel.clone();
        session.source = format!("source-{sentinel}");
        session.source_path = PathBuf::from(format!(
            "/tmp/app-sk-translations-module-version-two/{sentinel}.jsonl"
        ));
        session.title = Some(format!("prompt {sentinel}"));

        let mut session_clone = session.clone();
        let sessions =
            redacted_for_persistence(std::slice::from_mut(&mut session_clone)).expect("redaction");
        let session = &sessions[0];
        assert_eq!(session.id, sentinel);
        assert_eq!(session.external_id, sentinel);
        assert_eq!(session.source, format!("source-{sentinel}"));
        assert_eq!(
            session.source_path,
            PathBuf::from(format!(
                "/tmp/app-sk-translations-module-version-two/{sentinel}.jsonl"
            ))
        );
        assert_eq!(
            session.title.as_deref(),
            Some("prompt [OPENAI_KEY_REDACTED]")
        );
    }

    #[test]
    fn aider_fingerprint_ignores_unrelated_build_files_but_tracks_root_path() {
        let first = tempfile::tempdir().expect("first directory");
        let second = tempfile::tempdir().expect("second directory");
        let fingerprint = |root: &Path| {
            let mut hasher = Sha256::new();
            fingerprint_root(&mut hasher, "aider", root);
            format!("{:x}", hasher.finalize())
        };

        let initial = fingerprint(first.path());
        fs::create_dir_all(first.path().join("target")).expect("target directory");
        fs::write(first.path().join("target/x.json"), "unrelated").expect("unrelated file");
        assert_eq!(fingerprint(first.path()), initial);
        assert_ne!(fingerprint(second.path()), initial);

        fs::write(first.path().join(".aider.chat.history.md"), "fixture").expect("Aider fixture");
        assert_ne!(fingerprint(first.path()), initial);
    }

    fn set_modified(path: &Path, time: SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open file")
            .set_modified(time)
            .expect("set modified time");
    }

    fn aider_root_fingerprint(root: &Path) -> String {
        let mut hasher = Sha256::new();
        fingerprint_root(&mut hasher, "aider", root);
        format!("{:x}", hasher.finalize())
    }

    #[test]
    fn aider_projects_with_identical_history_metadata_do_not_share_cache() {
        let first = tempfile::tempdir().expect("first project");
        let second = tempfile::tempdir().expect("second project");
        let first_history = first.path().join(".aider.chat.history.md");
        let second_history = second.path().join(".aider.chat.history.md");
        fs::write(&first_history, "#### user\nfirst project\n").expect("first history");
        fs::write(&second_history, "#### user\nother project\n").expect("second history");
        let fixed_time = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        set_modified(&first_history, fixed_time);
        set_modified(&second_history, fixed_time);
        assert_eq!(
            fs::metadata(&first_history).expect("first metadata").len(),
            fs::metadata(&second_history)
                .expect("second metadata")
                .len()
        );
        assert_eq!(
            fs::metadata(&first_history)
                .expect("first metadata")
                .modified()
                .expect("first mtime"),
            fs::metadata(&second_history)
                .expect("second metadata")
                .modified()
                .expect("second mtime")
        );

        fs::create_dir_all(first.path().join("target")).expect("target directory");
        fs::write(first.path().join("target/x.json"), "unrelated").expect("unrelated file");

        let first_fingerprint = aider_root_fingerprint(first.path());
        let second_fingerprint = aider_root_fingerprint(second.path());
        assert_ne!(first_fingerprint, second_fingerprint);
        assert_eq!(aider_root_fingerprint(first.path()), first_fingerprint);

        let cache_path = first.path().join("cache/sessions.json");
        write_cache(&cache_path, &first_fingerprint, &[sample_session()], &[])
            .expect("cache write");
        assert!(matches!(
            read_cache(&cache_path, &first_fingerprint),
            CacheRead::Hit { .. }
        ));
        assert!(matches!(
            read_cache(&cache_path, &second_fingerprint),
            CacheRead::Miss(None)
        ));
    }

    #[test]
    fn aider_root_named_like_an_ignored_directory_is_still_fingerprinted() {
        // A project directory may itself be named "target" (or venv, etc.):
        // only CHILD directories with ignored names are skipped.
        let parent = tempfile::tempdir().expect("parent directory");
        for name in ["target", "venv", ".venv", "node_modules"] {
            let root = parent.path().join(name);
            fs::create_dir_all(&root).expect("project root");
            let history = root.join(".aider.chat.history.md");
            fs::write(&history, "#### user\nfirst\n").expect("history file");

            let initial = aider_root_fingerprint(&root);
            assert_eq!(aider_root_fingerprint(&root), initial);
            fs::write(&history, "#### user\nfirst\n#### user\nmore\n").expect("append");
            assert_ne!(
                aider_root_fingerprint(&root),
                initial,
                "root named {name:?} must be fingerprinted like any other project"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn fingerprint_follows_source_symlinks_and_survives_broken_ones() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().expect("outside directory");
        let target = outside.path().join("real.jsonl");
        fs::write(&target, "{\"type\":\"user\"}").expect("target transcript");

        let root = tempfile::tempdir().expect("source root");
        let link = root.path().join("linked.jsonl");
        symlink(&target, &link).expect("symlink");
        symlink(
            root.path().join("missing.jsonl"),
            root.path().join("broken.jsonl"),
        )
        .expect("broken symlink");
        // A symlink loop must never hang the walk; metadata lookup fails fast.
        symlink("loop.jsonl", root.path().join("loop.jsonl")).expect("symlink loop");

        let fingerprint = |root: &Path| {
            let mut hasher = Sha256::new();
            fingerprint_root(&mut hasher, "claude-code-native", root);
            format!("{:x}", hasher.finalize())
        };

        let initial = fingerprint(root.path());
        assert_eq!(fingerprint(root.path()), initial);
        fs::write(&target, "{\"type\":\"user\"}\n{\"type\":\"assistant\"}").expect("target update");
        assert_ne!(
            fingerprint(root.path()),
            initial,
            "a change to a symlinked transcript target must invalidate"
        );
    }

    #[test]
    fn skipped_sources_are_served_until_they_change() {
        let directory = tempfile::tempdir().expect("cache directory");
        let cache_path = directory.path().join("sessions.json");
        let skipped = directory.path().join("unreadable.jsonl");
        fs::write(&skipped, [0xff, 0xfe]).expect("skipped source");

        write_cache(
            &cache_path,
            "fingerprint",
            &[sample_session()],
            std::slice::from_ref(&skipped),
        )
        .expect("cache write");
        match read_cache(&cache_path, "fingerprint") {
            CacheRead::Hit {
                sessions,
                skipped_sources,
            } => {
                assert_eq!(sessions.len(), 1);
                assert_eq!(skipped_sources, 1);
            }
            CacheRead::Miss(_) => panic!("unchanged skipped source must hit"),
        }

        fs::write(&skipped, "{\"type\":\"user\"}").expect("source becomes readable");
        match read_cache(&cache_path, "fingerprint") {
            CacheRead::Miss(_) => {}
            CacheRead::Hit { .. } => panic!("a changed skipped source must invalidate"),
        }
    }
}
