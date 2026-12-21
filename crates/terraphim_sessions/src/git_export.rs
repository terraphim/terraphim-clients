//! Git provenance for verified session records and local worktree snapshots.

use crate::model::{Session, SessionId};
use crate::record::{EffectRecord, RecordBody, SessionRecord};
use crate::record_log::{FileRecordLog, log_path};
use crate::redaction::{
    redact_json_keys, redact_record_body, redact_session_content, redact_session_metadata,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

mod atif;
pub use atif::export_atif;

pub const SESSION_TRAILER: &str = "Terraphim-Session";
const SESSIONS: &str = "refs/terraphim/sessions";
const THREADS: &str = "refs/terraphim/threads";

/// Git operations anchored to the discovered worktree.
pub struct Repository {
    root: PathBuf,
    inherited_index: Option<OsString>,
}

impl Repository {
    pub fn open(directory: &Path) -> Result<Self> {
        let mut repo = Self {
            root: directory.to_path_buf(),
            inherited_index: std::env::var_os("GIT_INDEX_FILE"),
        };
        repo.root = PathBuf::from(repo.text(["rev-parse", "--show-toplevel"])?);
        Ok(repo)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve the session's working directory within this exact Git worktree.
    pub fn project_prefix(&self, session: &Session) -> Option<PathBuf> {
        let project = Path::new(session.metadata.project_path.as_deref()?);
        if !project.is_absolute() {
            return None;
        }
        let project = project.canonicalize().ok()?;
        let prefix = project.strip_prefix(&self.root).ok()?;
        if !prefix.as_os_str().is_empty() && Self::open(&project).ok()?.root != self.root {
            return None;
        }
        Some(prefix.to_path_buf())
    }

    fn git(&self) -> Command {
        let mut git = Command::new("git");
        git.current_dir(&self.root);
        for key in [
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_NAMESPACE",
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_PREFIX",
        ] {
            git.env_remove(key);
        }
        git.env("GIT_NO_REPLACE_OBJECTS", "1");
        git
    }

    fn run(
        &self,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        input: Option<&[u8]>,
        index: Option<&OsStr>,
    ) -> Result<Output> {
        let mut git = self.git();
        git.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(index) = index {
            git.env("GIT_INDEX_FILE", index);
        }
        let mut child = git
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .context("starting Git")?;
        if let Some(bytes) = input {
            let mut stdin = child.stdin.take().expect("piped Git stdin");
            return std::thread::scope(|scope| {
                let writer = scope.spawn(move || stdin.write_all(bytes));
                let output = child.wait_with_output()?;
                if output.status.success() {
                    writer.join().expect("Git stdin writer panicked")?;
                }
                Ok(output)
            });
        }
        Ok(child.wait_with_output()?)
    }

    fn checked(output: Output, operation: &str) -> Result<Vec<u8>> {
        ensure!(
            output.status.success(),
            "Git {operation} failed ({})",
            output.status
        );
        Ok(output.stdout)
    }

    fn bytes(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
        Self::checked(self.run(args, input, None)?, args[0])
    }

    fn text(&self, args: impl AsRef<[&'static str]>) -> Result<String> {
        let args = args.as_ref();
        line(self.bytes(args, None)?)
    }

    pub fn git_path(&self, name: &str) -> Result<PathBuf> {
        Ok(PathBuf::from(line(self.bytes(
            &["rev-parse", "--path-format=absolute", "--git-path", name],
            None,
        )?)?))
    }

    pub fn common_dir(&self) -> Result<PathBuf> {
        Ok(PathBuf::from(self.text([
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ])?))
    }

    pub fn config(&self, key: &str) -> Result<Option<String>> {
        self.config_value(&["config", "--local", "--get", key])
    }

    fn config_value(&self, args: &[&str]) -> Result<Option<String>> {
        let output = self.run(args, None, None)?;
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(None);
        }
        Ok(Some(line(Self::checked(output, "config")?)?))
    }

    pub fn export_enabled(&self) -> Result<bool> {
        Ok(self
            .config_value(&[
                "config",
                "--local",
                "--type=bool",
                "--get",
                "terraphim.sessions.push",
            ])?
            .is_some_and(|value| value == "true"))
    }

    pub fn staged_paths(&self) -> Result<Vec<PathBuf>> {
        let args = [
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "-z",
            "--",
        ];
        let bytes = Self::checked(
            self.run(args, None, self.inherited_index.as_deref())?,
            "diff",
        )?;
        // Session paths are UTF-8. A name that cannot be represented cannot match one.
        Ok(bytes
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty())
            .filter_map(|path| std::str::from_utf8(path).ok())
            .map(PathBuf::from)
            .collect())
    }

    pub fn provenance_refs(&self) -> Result<Vec<String>> {
        let refs = self.text(["for-each-ref", "--format=%(refname)", SESSIONS, THREADS])?;
        Ok(refs.lines().map(str::to_owned).collect())
    }

    fn blob(&self, bytes: &[u8]) -> Result<String> {
        line(self.bytes(&["hash-object", "-w", "--stdin"], Some(bytes))?)
    }

    fn resolve(&self, revision: &str) -> Result<String> {
        line(self.bytes(
            &["rev-parse", "--verify", "--end-of-options", revision],
            None,
        )?)
    }
}

fn line(bytes: Vec<u8>) -> Result<String> {
    let mut text = String::from_utf8(bytes)?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(text)
}

fn session_component(id: &SessionId) -> Result<String> {
    ensure!(
        redact_session_content(id) == *id
            && !id
                .chars()
                .any(|character| character.is_control() || character.is_whitespace()),
        "unsafe session identifier"
    );
    let filename = log_path(Path::new(""), id)?;
    Ok(filename
        .file_stem()
        .context("missing session identifier")?
        .to_string_lossy()
        .into_owned())
}

pub fn session_ref(id: &SessionId) -> Result<String> {
    let component = session_component(id)?;
    let shard = if component.len() >= 2 {
        &component[..2]
    } else {
        "00"
    };
    Ok(format!("{SESSIONS}/{shard}/{component}"))
}

fn turn_ref(id: &SessionId, turn: u64) -> Result<String> {
    ensure!(turn > 0, "turn must be positive");
    Ok(format!("{THREADS}/{}/turns/{turn}", session_component(id)?))
}

fn verified_records(log: &FileRecordLog, session: &Session) -> Result<Vec<SessionRecord>> {
    session_component(&session.id)?;
    let mut records = log
        .records()
        .map_err(|_| anyhow::anyhow!("session record log failed verification"))?;
    ensure!(!records.is_empty(), "session contains no records");
    for record in &mut records {
        ensure!(
            record.session_id == session.id,
            "session and record log differ"
        );
        redact_record_body(&mut record.body);
    }
    Ok(records)
}

fn metadata(session: &Session, records: &[SessionRecord]) -> Value {
    let mut session = session.clone();
    redact_session_metadata(&mut session);
    let mut commits = Vec::new();
    let mut lease_ids = Vec::new();
    for record in records {
        match &record.body {
            RecordBody::Effect(EffectRecord::Commit { commit }) => commits.push(commit),
            RecordBody::Effect(EffectRecord::LeaseAcquired { lease_id, .. })
            | RecordBody::Effect(EffectRecord::Push {
                lease_id: Some(lease_id),
                ..
            }) => {
                lease_ids.push(lease_id);
            }
            _ => {}
        }
    }
    let mut value = json!({
        "schema_version": 1,
        "session_id": session.id,
        "source": session.source,
        "external_id": session.external_id,
        "title": session.title,
        "started_at": session.started_at,
        "ended_at": session.ended_at,
        "metadata": session.metadata,
        "commits": commits,
        "lease_ids": lease_ids,
    });
    crate::redaction::redact_json_value(&mut value);
    redact_json_keys(&mut value);
    value
}

/// Export the session as a redacted Git commit and return its object ID.
pub fn export_session(repo: &Repository, session: &Session, log: &FileRecordLog) -> Result<String> {
    export_sessions(repo, [(session, log)])?
        .pop()
        .context("missing exported session commit")
}

/// Prepare all redacted trees before replacing any session refs.
pub fn export_sessions<'a>(
    repo: &Repository,
    sessions: impl IntoIterator<Item = (&'a Session, &'a FileRecordLog)>,
) -> Result<Vec<String>> {
    ensure!(
        repo.export_enabled()?,
        "repository session export is disabled"
    );
    let mut refs = BTreeMap::new();
    for (session, log) in sessions {
        let reference = session_ref(&session.id)?;
        let tree = session_tree(repo, session, log)?;
        if let Some(previous) = refs.insert(reference, tree.clone()) {
            ensure!(
                previous == tree,
                "session sources produced conflicting export metadata"
            );
        }
    }
    let mut transaction = String::new();
    let mut commits = Vec::with_capacity(refs.len());
    for (reference, tree) in refs {
        use std::fmt::Write as _;
        // An exact ref lookup is essential. Failure to read an existing ref
        // must never be treated as permission to replace it.
        let previous = line(repo.bytes(
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                &reference,
            ],
            None,
        )?)?;
        let previous = previous
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find_map(|(name, oid)| (name == reference).then_some(oid));
        let commit = session_commit(repo, &tree, previous)?;
        if let Some(previous) = previous {
            writeln!(
                transaction,
                "option no-deref\nupdate {reference} {commit} {previous}"
            )?;
        } else {
            writeln!(transaction, "option no-deref\ncreate {reference} {commit}")?;
        }
        commits.push(commit);
    }
    if !transaction.is_empty() {
        repo.bytes(&["update-ref", "--stdin"], Some(transaction.as_bytes()))?;
    }
    Ok(commits)
}

const SNAPSHOT_SUBJECT: &str = "Terraphim redacted session snapshot";
const SNAPSHOT_AUTHOR: &str = "Terraphim session export <session@terraphim.localhost>";

fn session_commit(repo: &Repository, tree: &str, previous: Option<&str>) -> Result<String> {
    let mut args = vec![
        "-c",
        "commit.gpgSign=false",
        "-c",
        "user.name=Terraphim session export",
        "-c",
        "user.email=session@terraphim.localhost",
        "commit-tree",
        tree,
    ];
    if let Some(previous) = previous {
        // Never parent a checkout, checkpoint, merge, or another session's records.
        // A new export only ever publishes earlier versions of this same redacted log.
        ensure!(
            line(repo.bytes(&["cat-file", "-t", previous], None)?)? == "commit",
            "session ref does not name an export commit"
        );
        let records = repo.bytes(&["show", &format!("{tree}:records.jsonl")], None)?;
        let expected_meta: Value = serde_json::from_slice(
            &repo.bytes(&["show", &format!("{tree}:metadata.json")], None)?,
        )?;
        let history = line(repo.bytes(
            &[
                "log",
                "--format=%H%x09%P%x09%an <%ae>%x09%cn <%ce>%x09%s",
                previous,
                "--",
            ],
            None,
        )?)?;
        ensure!(
            !history.is_empty(),
            "session ref does not name an export commit"
        );
        for entry in history.lines() {
            let fields: Vec<_> = entry.splitn(5, '\t').collect();
            ensure!(
                fields.len() == 5
                    && fields[1].split_whitespace().count() <= 1
                    && fields[2] == SNAPSHOT_AUTHOR
                    && fields[3] == SNAPSHOT_AUTHOR
                    && fields[4] == SNAPSHOT_SUBJECT,
                "session ref contains non-export history"
            );
            let oid = fields[0];
            let message = repo.bytes(&["show", "-s", "--format=%B", oid], None)?;
            ensure!(
                message == format!("{SNAPSHOT_SUBJECT}\n\n").as_bytes(),
                "unexpected session commit message"
            );
            ensure!(
                line(repo.bytes(
                    &[
                        "ls-tree",
                        "--format=%(objectmode) %(objecttype) %(path)",
                        oid
                    ],
                    None
                )?)? == "100644 blob metadata.json\n100644 blob records.jsonl",
                "unexpected session tree"
            );
            let prior = repo.bytes(&["show", &format!("{oid}:records.jsonl")], None)?;
            ensure!(
                !prior.is_empty() && records.starts_with(&prior),
                "export would replace recorded history"
            );
            let metadata: Value = serde_json::from_slice(
                &repo.bytes(&["show", &format!("{oid}:metadata.json")], None)?,
            )?;
            let mut sanitised = metadata.clone();
            crate::redaction::redact_json_value(&mut sanitised);
            redact_json_keys(&mut sanitised);
            ensure!(
                sanitised == metadata
                    && metadata.as_object().is_some_and(|fields| fields
                        .keys()
                        .all(|key| expected_meta.get(key).is_some())),
                "unexpected session metadata"
            );
            ensure!(
                metadata["session_id"] == expected_meta["session_id"]
                    && metadata["schema_version"] == 1,
                "session ref belongs to another session"
            );
        }
        if repo.resolve(&format!("{previous}^{{tree}}"))? == tree {
            return Ok(previous.to_owned());
        }
        args.extend(["-p", previous]);
    }
    line(repo.bytes(&args, Some(format!("{SNAPSHOT_SUBJECT}\n").as_bytes()))?)
}

fn session_tree(repo: &Repository, session: &Session, log: &FileRecordLog) -> Result<String> {
    let mut records = verified_records(log, session)?;
    if let Some(prefix) = repo.project_prefix(session) {
        for record in &mut records {
            let RecordBody::Effect(EffectRecord::FileWrite { path, .. }) = &mut record.body else {
                continue;
            };
            if let Some(relative) =
                crate::producer::repo_relative_write(Path::new(path), repo.root(), &prefix)
                    .and_then(|path| path.into_os_string().into_string().ok())
            {
                *path = redact_session_content(&relative);
            }
        }
    }
    let metadata = metadata(session, &records);
    let mut jsonl = Vec::new();
    for record in &records {
        serde_json::to_writer(&mut jsonl, record)?;
        jsonl.push(b'\n');
    }
    let records = repo.blob(&jsonl)?;
    let metadata = repo.blob(&serde_json::to_vec(&metadata)?)?;
    let entries =
        format!("100644 blob {metadata}\tmetadata.json\n100644 blob {records}\trecords.jsonl\n");
    line(repo.bytes(&["mktree"], Some(entries.as_bytes()))?)
}

/// Publish exactly one freshly exported session commit to a named remote.
pub fn push_session(
    repo: &Repository,
    session: &Session,
    log: &FileRecordLog,
    remote: &str,
) -> Result<()> {
    ensure!(
        !remote.is_empty()
            && remote
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            && !remote.starts_with('-'),
        "invalid Git remote name"
    );
    let remotes = repo.text(["remote"])?;
    ensure!(
        remotes.lines().any(|name| name == remote),
        "unknown Git remote"
    );
    let tree = export_session(repo, session, log)?;
    let refspec = format!("{tree}:{}", session_ref(&session.id)?);
    let mirror = format!("remote.{remote}.mirror=false");
    // Avoid all implicit ref additions, including configured followed tags.
    // A pre-push hook still runs under Git's usual rules.
    Repository::checked(
        repo.run(
            [
                "-c",
                &mirror,
                "push",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "--",
                remote,
                &refspec,
            ],
            None,
            None,
        )?,
        "push",
    )?;
    Ok(())
}

/// Capture the current worktree in a separate index and create an immutable
/// local checkpoint. A repeat event for an existing turn is idempotent.
pub fn checkpoint_turn(repo: &Repository, id: &SessionId, turn: u64) -> Result<String> {
    ensure!(
        repo.export_enabled()?,
        "repository session export is disabled"
    );
    let reference = turn_ref(id, turn)?;
    let existing = repo.run(["show-ref", "--verify", "--hash", &reference], None, None)?;
    if existing.status.success() {
        return line(existing.stdout);
    }
    let temp = tempfile::tempdir_in(
        repo.git_path("objects")?
            .parent()
            .context("missing Git directory")?,
    )?;
    let index = temp.path().join("index");
    let index = Some(index.as_os_str());
    let tracked = repo.bytes(&["ls-files", "--stage", "-z"], None)?;
    Repository::checked(
        repo.run(
            ["update-index", "-z", "--index-info"],
            Some(&tracked),
            index,
        )?,
        "update-index",
    )?;
    Repository::checked(repo.run(["add", "-A", "--", "."], None, index)?, "add")?;
    let tree = line(Repository::checked(
        repo.run(["write-tree"], None, index)?,
        "write-tree",
    )?)?;
    let parent = repo.run(["rev-parse", "--verify", "HEAD^{commit}"], None, None)?;
    let mut args = vec![
        "-c",
        "commit.gpgSign=false",
        "-c",
        "user.name=Terraphim",
        "-c",
        "user.email=terraphim@localhost",
        "commit-tree",
        &tree,
    ];
    let parent_id;
    if parent.status.success() {
        parent_id = line(parent.stdout)?;
        args.extend(["-p", &parent_id]);
    }
    let commit = line(repo.bytes(&args, Some(b"Terraphim local turn checkpoint\n"))?)?;
    // An empty expected value makes update-ref a create-only operation for either object format.
    repo.bytes(&["update-ref", "--no-deref", &reference, &commit, ""], None)?;
    Ok(commit)
}

/// Create a detached linked worktree at a named turn. The checkpoint stays
/// outside the branch namespace used by ordinary branch pushes.
pub fn fork_turn(repo: &Repository, id: &SessionId, turn: u64, path: &Path) -> Result<()> {
    let commit = repo.resolve(&format!("{}^{{commit}}", turn_ref(id, turn)?))?;
    Repository::checked(
        repo.run(
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--detach"),
                OsStr::new("--"),
                path.as_os_str(),
                OsStr::new(&commit),
            ],
            None,
            None,
        )?,
        "worktree add",
    )?;
    Ok(())
}

/// Extract Entire checkpoint IDs from the commit body and read their pinned
/// trees. Squash commit bodies may contain multiple trailer lines.
pub fn entire_checkpoints(repo: &Repository, revision: &str) -> Result<Vec<EntireCheckpointView>> {
    let commit = repo.resolve(&format!("{revision}^{{commit}}"))?;
    let message = line(repo.bytes(&["show", "-s", "--format=%B", &commit, "--"], None)?)?;
    let mut seen = std::collections::HashSet::new();
    message
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("Entire-Checkpoint:")
                .map(str::trim)
        })
        .filter(|id| seen.insert(*id))
        .map(|id| read_entire_checkpoint(repo, id))
        .collect()
}

#[derive(Debug, serde::Serialize)]
pub struct EntireCheckpointView {
    pub metadata: Value,
    pub sessions: Vec<EntireSessionView>,
}

#[derive(Debug, serde::Serialize)]
pub struct EntireSessionView {
    pub metadata: Value,
    pub transcript: Vec<Value>,
}

pub fn read_entire_checkpoint(repo: &Repository, id: &str) -> Result<EntireCheckpointView> {
    ensure!(
        id.len() == 26
            && id
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
        "invalid Entire checkpoint identifier"
    );
    let shard = id[id.len() - 2..].to_ascii_lowercase();
    let reference = format!("refs/entire/checkpoints/{shard}/{id}");
    let tree = repo.resolve(&format!("{reference}^{{tree}}"))?;
    let read = |path: &str| -> Result<Vec<u8>> {
        let path = path.strip_prefix('/').unwrap_or(path);
        if path.is_empty()
            || path
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | ".."))
        {
            bail!("invalid Entire checkpoint tree path");
        }
        repo.bytes(&["cat-file", "blob", &format!("{tree}:{path}")], None)
    };
    let mut metadata: Value = serde_json::from_slice(&read("metadata.json")?)?;
    ensure!(
        metadata["checkpoint_id"] == id,
        "Entire checkpoint metadata does not match ref"
    );
    let mut sessions = Vec::new();
    for entry in metadata["sessions"]
        .as_array()
        .context("missing Entire sessions")?
    {
        let session: Value = serde_json::from_slice(&read(
            entry["metadata"]
                .as_str()
                .context("missing Entire session metadata pointer")?,
        )?)?;
        let transcript = line(read(
            entry["compact_transcript"]
                .as_str()
                .context("missing Entire transcript pointer")?,
        )?)?;
        sessions.push(EntireSessionView {
            metadata: session,
            transcript: transcript
                .lines()
                .filter(|line| !line.is_empty())
                .map(serde_json::from_str)
                .collect::<std::result::Result<_, _>>()?,
        });
    }
    crate::redaction::redact_json_value(&mut metadata);
    redact_json_keys(&mut metadata);
    for session in &mut sessions {
        for value in std::iter::once(&mut session.metadata).chain(session.transcript.iter_mut()) {
            crate::redaction::redact_json_value(value);
            redact_json_keys(value);
        }
    }
    Ok(EntireCheckpointView { metadata, sessions })
}
