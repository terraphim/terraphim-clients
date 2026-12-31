//! The apply record of a `news` application, written ahead of the commit.
//!
//! The crate commits a revision and only then records it. So what that record will say is kept in
//! `<store>/apply-pending.json` before the commit, and written to the run's `applied.jsonl` from
//! there: at once, or by the next command that locks the store if this one is interrupted or
//! cannot write the log.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use terraphim_librarian::gate::apply_all;
use terraphim_librarian::proposal::NO_REVISION;
use terraphim_librarian::{Layer, Proposal, RunDir, Store, run};

use super::publish::{exists, is_revision};
use super::sources::{head, restore_empty_folders};
use super::text::{read_json, write_json};
use crate::librarian::{self, LibrarianHost};

const PENDING: &str = "apply-pending.json";
pub(super) const LOG: &str = "applied.jsonl";

/// One proposal that an application takes, as `applied.jsonl` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Taken {
    id: String,
    sha: String,
    state: String,
}

/// One line of `applied.jsonl`. While it waits, `to` is the revision that the application is to
/// create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Record {
    at: String,
    from: String,
    #[serde(default)]
    to: String,
    applied: Vec<Taken>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Pending {
    log: PathBuf,
    record: Record,
}

/// Where a record waits while it is not yet in its log.
pub(super) fn pending_path(store: &Path) -> PathBuf {
    store.join(PENDING)
}

/// What applying the run in `run` to `store` at `from` would record; `None` if it would commit
/// nothing.
pub(super) fn expected<H: LibrarianHost>(
    host: &H,
    store: &Path,
    from: String,
    proposals: &Path,
    run: &Path,
) -> Result<Option<Record>> {
    let file = librarian::load(proposals)?;
    let dir = RunDir::at(run);
    let gate = dir.gate().map_err(|e| anyhow!(e))?;
    let rows = run::states_by(
        &file,
        gate.as_ref(),
        &dir.verdicts().map_err(|e| anyhow!(e))?,
        &dir.human().map_err(|e| anyhow!(e))?,
        &|p| host.prompt_sha(p),
    )
    .map_err(|e| anyhow!(e))?;
    let approved: Vec<_> = rows.iter().filter(|row| row.state.approved()).collect();
    if approved.is_empty() {
        return Ok(None);
    }
    let Some(to) = intended(store, &from, approved.iter().map(|row| row.proposal))? else {
        return Ok(None);
    };
    let applied = approved
        .iter()
        .map(|row| Taken {
            id: row.proposal.id.clone(),
            sha: row.sha.clone(),
            state: row.state.as_str().to_string(),
        })
        .collect();
    Ok(Some(Record {
        at: jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string(),
        from,
        to,
        applied,
    }))
}

/// The id of the revision that applying `proposals` to the revision `from` of `store` makes.
///
/// The crate derives an id from the parent and the files alone, so it is found by committing the
/// same layer to an empty scratch store. `None` if the proposals cannot be applied, which the
/// crate then refuses to do too.
fn intended<'a>(
    store: &Path,
    from: &str,
    proposals: impl IntoIterator<Item = &'a Proposal>,
) -> Result<Option<String>> {
    let parent = (from != NO_REVISION).then_some(from);
    let base = match parent {
        Some(revision) => Store::open(store).load(revision)?,
        None => Layer::default(),
    };
    let Ok(after) = apply_all(&base, proposals) else {
        return Ok(None);
    };
    let scratch = tempfile::tempdir()?;
    if let Some(revision) = parent {
        std::fs::write(scratch.path().join("HEAD"), format!("{revision}\n"))?;
    }
    Ok(Some(Store::open(scratch.path()).commit(parent, &after)?))
}

/// Keep `record`, which belongs in the log of the run folder `run`, until [`settle`] writes it
/// there. The caller holds the lock on `store`, and commits next.
pub(super) fn expect(store: &Path, run: &Path, record: Record) -> Result<()> {
    let log = std::path::absolute(run.join(LOG))?;
    // Refused now, while nothing is committed; [`append`] checks again when it opens the log.
    own_file(&log).context("nothing was applied")?;
    write_json(&pending_path(store), &Pending { log, record })
}

/// Write the waiting record to its log if `HEAD` is the revision it names, and drop it if `HEAD`
/// has not moved. No other `HEAD` can be shown to come from that application, so the record is
/// then kept for a human. Returns the revision that was recorded. The caller holds the lock on
/// `store`.
pub(super) fn settle(store: &Path) -> Result<Option<String>> {
    let path = pending_path(store);
    if !exists(&path)? {
        return Ok(None);
    }
    let Pending { log, record } =
        serde_json::from_value(read_json(&path)?).with_context(|| path.display().to_string())?;
    let from = record.from.clone();
    if !(log.is_absolute()
        && log.file_name().is_some_and(|n| n == LOG)
        && (from == NO_REVISION || is_revision(&from))
        && (record.to.is_empty() || is_revision(&record.to)))
    {
        bail!(
            "{} is not an apply record that can be trusted",
            path.display()
        );
    }
    let current = head(store)?;
    let done = || std::fs::remove_file(&path).with_context(|| path.display().to_string());
    if current == from {
        done()?;
        return Ok(None);
    }
    let line = serde_json::to_string(&record)?;
    let kept = || {
        format!(
            "its record is kept in {} until it is in {}: {line}",
            path.display(),
            log.display()
        )
    };
    if current != record.to {
        bail!(
            "store HEAD is {current}, which is not the revision this application was to create: a human checks which holds this application; {}",
            kept()
        );
    }
    restore_empty_folders(store)?;
    let revisions = Store::open(store);
    let parent = revisions.parent(&current).with_context(kept)?;
    if parent.as_deref().unwrap_or(NO_REVISION) != from || !revisions.forks()?.is_empty() {
        bail!(
            "store HEAD is {current}, and it or another revision is not on the line from {from}: a human checks which holds this application; {}",
            kept()
        );
    }
    append(&log, &path, &record, &line).with_context(|| {
        format!(
            "revision {current} is committed, but {} was not written; {}",
            log.display(),
            kept()
        )
    })?;
    done()?;
    Ok(Some(current))
}

fn not_its_own(log: &Path) -> io::Error {
    io::Error::other(format!(
        "{} is not a file of its own (a link, a folder or a special file)",
        log.display()
    ))
}

/// What is at `log`, if anything. Only a regular file with no other name may be the apply log:
/// anything else can share its content with another file, which may be the waiting record.
fn own_file(log: &Path) -> io::Result<Option<Metadata>> {
    match std::fs::symlink_metadata(log) {
        Ok(found) if found.is_file() && found.nlink() == 1 => Ok(Some(found)),
        Ok(_) => Err(not_its_own(log)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Open the log for appending, and show that what was opened is the file that was found, or a new
/// one, and is not the record that waits in `pending`.
fn open_log(log: &Path, pending: &Path) -> io::Result<File> {
    let found = own_file(log)?;
    let mut options = OpenOptions::new();
    // `create_new` never follows a link, not even one that leads nowhere.
    options
        .read(true)
        .append(true)
        .create_new(found.is_none())
        .mode(0o600);
    let file = options.open(log)?;
    let identity = |m: &Metadata| (m.dev(), m.ino());
    let opened = file.metadata()?;
    if opened.nlink() != 1
        || identity(&opened) == identity(&File::open(pending)?.metadata()?)
        || found.is_some_and(|found| identity(&found) != identity(&opened))
    {
        return Err(not_its_own(log));
    }
    Ok(file)
}

/// Add `line` to the log unless `record` is already in it.
fn append(log: &Path, pending: &Path, record: &Record, line: &str) -> io::Result<()> {
    let mut file = open_log(log, pending)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let present = text
        .lines()
        .any(|l| serde_json::from_str::<Record>(l).is_ok_and(|r| r == *record));
    if !present {
        // A write cut short leaves part of a line, which must not run into this one.
        let gap = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        file.write_all(format!("{gap}{line}\n").as_bytes())?;
    }
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use terraphim_librarian::Layer;

    use super::super::publish::lock_store;
    use super::*;

    fn commit(store: &Path, from: Option<&str>, class: &str) -> String {
        let mut layer = Layer::default();
        layer.data.classes.insert(class.into(), "c".into());
        Store::open(store).commit(from, &layer).unwrap()
    }

    /// The id of the first revision that holds the class "a".
    fn first_a() -> String {
        commit(tempfile::tempdir().unwrap().path(), None, "a")
    }

    fn record() -> Record {
        Record {
            at: "2099-01-02T00:00:00Z".into(),
            from: NO_REVISION.into(),
            to: first_a(),
            applied: vec![Taken {
                id: "C1".into(),
                sha: "s".into(),
                state: "approved-human".into(),
            }],
        }
    }

    /// A store and a run folder, with a record waiting and nothing committed yet.
    fn waiting() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (store, run) = (dir.path().join("store"), dir.path().join("run"));
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir_all(&run).unwrap();
        expect(&store, &run, record()).unwrap();
        (dir, store, run.join(LOG))
    }

    fn line(to: &str) -> String {
        let mut record = record();
        record.to = to.into();
        serde_json::to_string(&record).unwrap() + "\n"
    }

    #[test]
    fn an_application_interrupted_after_its_commit_is_recorded_by_the_next_lock() {
        let (_dir, store, log) = waiting();
        let rev = commit(&store, None, "a");
        drop(lock_store(&store).unwrap());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), line(&rev));
        assert!(!pending_path(&store).exists());
    }

    #[test]
    fn an_application_interrupted_before_its_commit_records_nothing() {
        let (_dir, store, log) = waiting();
        drop(lock_store(&store).unwrap());
        assert!(!log.exists() && !pending_path(&store).exists());
    }

    #[test]
    fn a_record_already_written_is_not_written_twice() {
        let (_dir, store, log) = waiting();
        let rev = commit(&store, None, "a");
        std::fs::write(&log, line(&rev)).unwrap();
        assert_eq!(settle(&store).unwrap(), Some(rev.clone()));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), line(&rev));
    }

    #[test]
    fn a_line_cut_short_does_not_swallow_the_record() {
        let (_dir, store, log) = waiting();
        let rev = commit(&store, None, "a");
        std::fs::write(&log, "{\"at\":").unwrap();
        settle(&store).unwrap();
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text, format!("{{\"at\":\n{}", line(&rev)));
    }

    #[test]
    fn a_head_that_is_not_the_application_keeps_the_record_for_a_human() {
        let (_dir, store, log) = waiting();
        let first = commit(&store, None, "a");
        commit(&store, Some(&first), "b");
        let error = format!("{:#}", lock_store(&store).err().unwrap());
        assert!(error.contains("a human checks"), "{error}");
        assert!(!log.exists() && pending_path(&store).is_file());
    }

    #[test]
    fn a_record_that_names_no_revision_is_kept_for_a_human() {
        let (dir, store, log) = waiting();
        let mut unnamed = record();
        unnamed.to.clear();
        expect(&store, &dir.path().join("run"), unnamed).unwrap();
        commit(&store, None, "a");
        let error = format!("{:#}", settle(&store).err().unwrap());
        assert!(error.contains("a human checks"), "{error}");
        assert!(!log.exists() && pending_path(&store).is_file());
    }

    /// Settle with the log made a second name of the pending record, then repair and settle.
    fn keeps_the_record_from_a_log_that_is_itself(link: impl FnOnce(&Path, &Path)) {
        let (_dir, store, log) = waiting();
        let rev = commit(&store, None, "a");
        let pending = pending_path(&store);
        let intent = std::fs::read(&pending).unwrap();
        link(&pending, &log);
        let error = format!("{:#}", settle(&store).expect_err("settled into itself"));
        assert!(error.contains("not a file of its own"), "{error}");
        assert_eq!(std::fs::read(&pending).unwrap(), intent);
        assert_eq!(head(&store).unwrap(), rev);
        std::fs::remove_file(&log).unwrap();
        assert_eq!(settle(&store).unwrap(), Some(rev.clone()));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), line(&rev));
        assert!(!pending.exists());
    }

    #[test]
    fn a_log_that_is_a_symbolic_link_to_the_pending_record_keeps_it() {
        keeps_the_record_from_a_log_that_is_itself(|pending, log| {
            std::os::unix::fs::symlink(pending, log).unwrap();
        });
    }

    #[test]
    fn a_log_that_is_a_hard_link_to_the_pending_record_keeps_it() {
        keeps_the_record_from_a_log_that_is_itself(|pending, log| {
            std::fs::hard_link(pending, log).unwrap();
        });
    }
}
