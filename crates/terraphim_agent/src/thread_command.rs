use crate::{CommandOutputConfig, print_json_output};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use terraphim_sessions::connector::{ImportOptions, import_trajectory};
use terraphim_sessions::git_export::{
    Repository, SESSION_TRAILER, checkpoint_turn, entire_checkpoints, export_atif, export_session,
    export_sessions, fork_turn, push_session, session_ref,
};
use terraphim_sessions::producer::{
    records_from_session, trajectory_records_from_session, writes_staged,
};
use terraphim_sessions::record::{AppendOutcome, RecordError, SessionRecord};
use terraphim_sessions::record_log::FileRecordLog;
use terraphim_sessions::{Session, SessionService};

#[derive(Subcommand, Debug)]
pub(crate) enum ThreadSub {
    /// Install the Git message hook or handle an agent turn-end event
    Hooks {
        #[command(subcommand)]
        sub: HookSub,
    },
    /// Add session trailers for recent successful writes to staged files
    CommitMsg {
        message: PathBuf,
        // The original Git hook receives the same arguments.
        #[arg(hide = true)]
        commit_source: Option<String>,
        #[arg(hide = true)]
        commit_oid: Option<String>,
    },
    /// Export a redacted session
    Export {
        #[command(flatten)]
        input: SessionInput,
        #[arg(long, value_enum, default_value = "git")]
        format: ExportFormat,
        /// Explicitly publish this session ref to a named Git remote
        #[arg(long, value_name = "REMOTE")]
        push: Option<String>,
    },
    /// Snapshot the current worktree at a turn's opening sequence
    Checkpoint {
        #[command(flatten)]
        input: SessionInput,
        #[arg(long)]
        turn: Option<u64>,
    },
    /// Create a detached linked worktree at a local turn checkpoint
    Fork {
        session: String,
        #[arg(long)]
        turn: u64,
        /// Path for the new worktree, relative to the current directory
        path: PathBuf,
    },
    /// Show local refs, export settings and optionally Entire checkpoints
    Status {
        /// Read Entire checkpoint pointers from this commit
        #[arg(long, value_name = "REVISION")]
        entire: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum HookSub {
    /// Install prepare-commit-msg, chaining an existing executable hook
    Install,
    /// Read a Claude Code Stop or Codex agent-turn-complete notification
    Capture {
        #[arg(long, value_enum)]
        source: Source,
        /// Override the notification's transcript path or the connector directory
        #[arg(long)]
        path: Option<PathBuf>,
        /// Codex notify passes its JSON payload as a positional argument
        payload: Option<String>,
    },
}

#[derive(Args, Debug)]
pub(crate) struct SessionInput {
    /// Full session ID, or the source's external ID
    session: String,
    #[arg(long, value_enum)]
    source: Option<Source>,
    /// Import only this file or directory (requires --source)
    #[arg(long, requires = "source")]
    path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum ExportFormat {
    Git,
    Atif,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Source {
    ClaudeCode,
    Codex,
}

impl Source {
    fn connector(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code-native",
            Self::Codex => "codex",
        }
    }

    fn path_key(self) -> &'static str {
        match self {
            Self::ClaudeCode => "terraphim.sessions.claudePath",
            Self::Codex => "terraphim.sessions.codexPath",
        }
    }

    async fn import(self, repo: &Repository, path: Option<&Path>) -> Result<Vec<Session>> {
        let service = SessionService::new();
        let Some(connector) = service.registry().get(self.connector()) else {
            return Ok(Vec::new());
        };
        let configured = repo
            .config(self.path_key())?
            .map(|path| repo.root().join(path));
        let path = path
            .map(Path::to_path_buf)
            .or(configured)
            .or_else(|| connector.default_path());
        let Some(path) = path.filter(|path| path.exists()) else {
            return Ok(Vec::new());
        };
        // Do not attach parser, command or transcript contents to CLI errors.
        service
            .import_from(self.connector(), &ImportOptions::new().with_path(path))
            .await
            .map_err(|_| anyhow::anyhow!("session source import failed"))
    }
}

impl SessionInput {
    async fn load(&self, repo: &Repository) -> Result<Session> {
        let mut matching = Vec::new();
        let sources = if self.source.is_some() {
            self.source.as_slice()
        } else {
            &[Source::ClaudeCode, Source::Codex]
        };
        for source in sources {
            matching.extend(
                source
                    .import(repo, self.path.as_deref())
                    .await?
                    .into_iter()
                    .filter(|s| s.id == self.session || s.external_id == self.session),
            );
        }
        match matching.len() {
            1 => Ok(matching.remove(0)),
            0 => bail!("session was not found in the selected sources"),
            _ => bail!("session identifier is ambiguous; select its source and transcript path"),
        }
    }
}

pub(crate) async fn run(sub: &ThreadSub, output: CommandOutputConfig) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let repo = Repository::open(&cwd)?;
    match sub {
        ThreadSub::Hooks {
            sub: HookSub::Install,
        } => install_hook(&repo),
        ThreadSub::Hooks {
            sub:
                HookSub::Capture {
                    source,
                    path,
                    payload,
                },
        } => {
            if !repo.export_enabled()? {
                return Ok(());
            }
            capture(&repo, *source, path.as_deref(), payload.as_deref()).await
        }
        ThreadSub::CommitMsg { message, .. } => {
            if repo.export_enabled()? {
                commit_message(&repo, message).await?;
            }
            Ok(())
        }
        ThreadSub::Export {
            input,
            format,
            push,
        } => {
            match format {
                ExportFormat::Git => ensure!(
                    repo.export_enabled()?,
                    "repository session export is disabled"
                ),
                ExportFormat::Atif => ensure!(push.is_none(), "--push requires Git export"),
            }
            let session = input.load(&repo).await?;
            match format {
                ExportFormat::Git => {
                    let _lock = lock(&repo)?;
                    let log = append(&repo, &session, records_from_session(&session))?;
                    if let Some(remote) = push {
                        push_session(&repo, &session, &log, remote)?;
                    } else {
                        export_session(&repo, &session, &log)?;
                    }
                    println!("{}", session_ref(&session.id)?);
                }
                ExportFormat::Atif => {
                    let session = import_trajectory(&session).await?;
                    let _lock = lock(&repo)?;
                    let records = trajectory_records_from_session(&session);
                    let log = append_to(&repo, &session, records, "atif-records-v1")?;
                    serde_json::to_writer_pretty(
                        io::stdout().lock(),
                        &export_atif(&session, &log)?,
                    )?;
                    println!();
                }
            }
            Ok(())
        }
        ThreadSub::Checkpoint { input, turn } => {
            ensure!(
                repo.export_enabled()?,
                "repository session export is disabled"
            );
            let session = input.load(&repo).await?;
            println!("{}", capture_turn(&repo, &session, *turn)?);
            Ok(())
        }
        ThreadSub::Fork {
            session,
            turn,
            path,
        } => fork_turn(&repo, session, *turn, &cwd.join(path)),
        ThreadSub::Status { entire } => {
            let refs = repo.provenance_refs()?;
            let enabled = repo.export_enabled()?;
            let hook = is_our_hook(&repo.git_path("hooks/prepare-commit-msg")?)?;
            let checkpoints = entire
                .as_ref()
                .map(|rev| entire_checkpoints(&repo, rev))
                .transpose()?;
            if output.is_machine_readable() {
                return print_json_output(
                    &json!({
                        "export_enabled": enabled,
                        "commit_hook_installed": hook,
                        "refs": refs,
                        "entire_checkpoints": checkpoints,
                    }),
                    output.mode,
                );
            }
            println!(
                "Session export: {}",
                if enabled { "enabled" } else { "disabled" }
            );
            println!("Commit hook: {}", if hook { "installed" } else { "absent" });
            for reference in refs {
                println!("{reference}");
            }
            if let Some(checkpoints) = checkpoints {
                println!("{}", serde_json::to_string_pretty(&checkpoints)?);
            }
            Ok(())
        }
    }
}

fn lock(repo: &Repository) -> Result<File> {
    let directory = repo.common_dir()?.join("terraphim-sessions");
    fs::create_dir_all(&directory)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("writer.lock"))?;
    file.try_lock()
        .context("another thread operation holds the session writer lock")?;
    Ok(file)
}

fn append(
    repo: &Repository,
    session: &Session,
    records: Vec<SessionRecord>,
) -> Result<FileRecordLog> {
    append_to(repo, session, records, "records")
}

fn append_to(
    repo: &Repository,
    session: &Session,
    records: Vec<SessionRecord>,
    ledger: &str,
) -> Result<FileRecordLog> {
    // Validate the identifier before serialising it or writing it on disk.
    session_ref(&session.id)?;
    ensure!(!records.is_empty(), "session contains no records");
    let directory = repo.common_dir()?.join("terraphim-sessions").join(ledger);
    let mut log = match FileRecordLog::create(&directory, &session.id) {
        Ok(log) => log,
        Err(RecordError::AlreadyExists(_)) => FileRecordLog::open(&directory, &session.id)
            .map_err(|_| anyhow::anyhow!("session record log failed verification"))?,
        Err(_) => bail!("could not create the session record log"),
    };
    for record in records {
        let sequence = record.sequence;
        let outcome = log
            .append(record)
            .map_err(|_| anyhow::anyhow!("could not append session record {sequence}"))?;
        ensure!(
            !matches!(outcome, AppendOutcome::Conflict { .. }),
            "session record conflict at sequence {sequence}"
        );
    }
    Ok(log)
}

async fn commit_message(repo: &Repository, path: &Path) -> Result<()> {
    let staged: HashSet<_> = repo.staged_paths()?.into_iter().collect();
    if staged.is_empty() {
        return Ok(());
    }
    let minutes = repo
        .config("terraphim.sessions.recentMinutes")?
        .map_or(Ok(120i64), |value| value.parse())
        .context("invalid session recency window")?;
    ensure!(
        (1..=525_600).contains(&minutes),
        "session recency window out of range"
    );
    let now = Timestamp::now();
    let since = now.checked_sub(SignedDuration::from_mins(minutes))?;
    let mut matched = Vec::new();
    for source in [Source::ClaudeCode, Source::Codex] {
        for session in source.import(repo, None).await? {
            let records = records_from_session(&session);
            if let Some(prefix) = repo.project_prefix(&session)
                && writes_staged(&records, repo.root(), &prefix, &staged, since, now)
            {
                matched.push((session, records));
            }
        }
    }
    if matched.is_empty() {
        return Ok(());
    }
    let original = fs::read_to_string(path)?;
    let _lock = lock(repo)?;
    let mut logs = Vec::new();
    let mut ids = BTreeSet::new();
    for (session, records) in matched {
        let log = append(repo, &session, records)?;
        ids.insert(session.id.clone());
        logs.push((session, log));
    }
    export_sessions(repo, logs.iter().map(|(session, log)| (session, log)))?;
    let mut trailers = Vec::new();
    for id in ids {
        let trailer = format!("{SESSION_TRAILER}: {id}");
        if !original.lines().any(|line| line.trim() == trailer) {
            trailers.push(trailer);
        }
    }
    if !trailers.is_empty() {
        // Git discards the verbose diff and everything after its scissors line.
        let scissors = " ------------------------ >8 ------------------------";
        let at = original
            .split_inclusive('\n')
            .scan(0, |offset, line| {
                let before = *offset;
                *offset += line.len();
                Some((before, line))
            })
            .find_map(|(offset, line)| {
                let comment = line.trim_end().strip_suffix(scissors)?;
                (!comment.is_empty() && !comment.chars().any(char::is_whitespace)).then_some(offset)
            })
            .unwrap_or(original.len());
        let (message, suffix) = original.split_at(at);
        let content = format!(
            "{}\n\n{}\n{}",
            message.trim_end_matches('\n'),
            trailers.join("\n"),
            suffix
        );
        replace_file(path, content.as_bytes(), fs::metadata(path)?.permissions())?;
    }
    Ok(())
}

async fn capture(
    repo: &Repository,
    source: Source,
    path: Option<&Path>,
    payload: Option<&str>,
) -> Result<()> {
    let mut bytes = Vec::new();
    if payload.is_none() {
        io::stdin()
            .lock()
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 1024 * 1024, "source event is too large");
    }
    let event: Value = serde_json::from_slice(payload.map_or(bytes.as_slice(), str::as_bytes))
        .map_err(|_| anyhow::anyhow!("invalid source event"))?;
    let (id, transcript) = match source {
        Source::ClaudeCode if event["hook_event_name"] == "Stop" => (
            event["session_id"].as_str(),
            event["transcript_path"].as_str(),
        ),
        Source::Codex if event["type"] == "agent-turn-complete" => {
            (event["thread-id"].as_str(), None)
        }
        _ => return Ok(()),
    };
    let Some(worktree) = event["cwd"]
        .as_str()
        .and_then(|cwd| Path::new(cwd).canonicalize().ok())
    else {
        bail!("source event has no accessible working directory");
    };
    if worktree != repo.root() && !worktree.starts_with(repo.root()) {
        return Ok(());
    }
    let input = SessionInput {
        session: id.context("missing source session identifier")?.to_owned(),
        source: Some(source),
        path: path
            .map(Path::to_path_buf)
            .or_else(|| transcript.map(PathBuf::from)),
    };
    let session = input.load(repo).await?;
    capture_turn(repo, &session, None)?;
    Ok(())
}

fn capture_turn(repo: &Repository, session: &Session, requested: Option<u64>) -> Result<String> {
    ensure!(
        repo.project_prefix(session).is_some(),
        "session belongs to another worktree"
    );
    let records = records_from_session(session);
    let latest = records
        .iter()
        .rev()
        .find_map(|record| record.turn_sequence)
        .context("session contains no named turn")?;
    ensure!(
        requested.is_none_or(|turn| turn == latest),
        "only the current turn can be captured"
    );
    let _lock = lock(repo)?;
    append(repo, session, records)?;
    checkpoint_turn(repo, &session.id, latest)
}

const HOOK_HEADER: &str = "#!/bin/sh\n# Terraphim session provenance hook v1\n";

fn is_our_hook(path: &Path) -> Result<bool> {
    match File::open(path) {
        Ok(hook) => {
            let mut header = Vec::new();
            hook.take(HOOK_HEADER.len() as u64)
                .read_to_end(&mut header)?;
            Ok(header == HOOK_HEADER.as_bytes())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn replace_file(path: &Path, data: &[u8], permissions: fs::Permissions) -> Result<()> {
    let directory = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(data)?;
    temporary.as_file().set_permissions(permissions)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(unix)]
fn install_hook(repo: &Repository) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let _lock = lock(repo)?;
    let path = repo.git_path("hooks/prepare-commit-msg")?;
    let parent = path.parent().context("missing Git hooks directory")?;
    fs::create_dir_all(parent)?;
    if is_our_hook(&path)? {
        return Ok(());
    }
    let executable = std::env::current_exe()?;
    let executable = executable
        .to_str()
        .context("agent executable path is not UTF-8")?;
    let executable = executable.replace('\'', "'\"'\"'");
    let previous = path.with_file_name("prepare-commit-msg.terraphim-original");
    let mut script = String::from(HOOK_HEADER);
    let existing = match fs::symlink_metadata(&path) {
        Ok(meta) => {
            let mode = fs::metadata(&path)?.permissions().mode();
            ensure!(
                (meta.is_file() || meta.is_symlink()) && mode & 0o111 != 0,
                "existing prepare-commit-msg hook must be an executable file"
            );
            script
                .push_str("\"${0%/*}/prepare-commit-msg.terraphim-original\" \"$@\" || exit $?\n");
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    script.push_str(&format!(
        "exec '{executable}' thread commit-msg -- \"$@\"\n"
    ));
    if existing {
        // A hard link preserves the original while the replacement is prepared.
        fs::hard_link(&path, &previous)?;
    }
    if let Err(error) = replace_file(&path, script.as_bytes(), fs::Permissions::from_mode(0o755)) {
        if existing {
            fs::remove_file(previous)?;
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_hook(_repo: &Repository) -> Result<()> {
    bail!("Git hook installation requires a Unix worktree")
}
