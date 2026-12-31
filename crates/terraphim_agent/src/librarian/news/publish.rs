//! Publishing as one locked, journalled transaction.
//!
//! Every cooperating writer of a store holds [`lock_store`]. A publication first records what it
//! is about to do in `<store>/publish-journal.json`, which lies outside every folder it replaces,
//! then runs its [`Step`]s. The commit point is the journal being marked committed: an
//! interrupted publication is rolled back before that mark and only cleaned up after it.
//!
//! Old folders are renamed into a holder beside their destination and are deleted only after a
//! commit, or after a rollback has put them back. No holder is removed when it is dropped.
//!
//! Nothing is deleted on the journal's word alone. Rollback removes a revision only if the folder
//! carries the mark that this transaction put in it before moving it into place. Cleanup removes
//! a replaced revision only if the run folder as it was, kept in its holder until then, records
//! creating it.
//!
//! Only `NotFound` means that something is absent. Any other failure to inspect the file system
//! stops recovery or leaves cleanup pending, with the journal and the backups in place.

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use terraphim_librarian::Store;
use terraphim_librarian::proposal::NO_REVISION;

use super::propose::created_by_run;
use super::record;
use super::sources::{head, restore_empty_folders};
use super::text::{read_json, write_atomic, write_json};

const JOURNAL: &str = "publish-journal.json";
/// Marks a holder or a staging folder as made by the transaction whose id it holds.
const MARKER: &str = "transaction";
/// Marks a holder whose replacement is complete, so it may have been moved into place.
const READY: &str = "ready";

/// Exclusive use of a store until dropped.
pub(crate) struct StoreLock {
    held: File,
    store: PathBuf,
}

impl StoreLock {
    /// The store that is locked.
    pub(crate) fn store(&self) -> &Path {
        &self.store
    }
}

impl Drop for StoreLock {
    /// Unlock rather than only close: a program being started elsewhere in this process holds a
    /// copy of the descriptor until it has replaced itself, and would keep the lock with it.
    fn drop(&mut self) {
        // Closing the descriptor, next, unlocks it too if this fails.
        let _ = self.held.unlock();
    }
}

/// Lock the store, then finish or roll back whatever an earlier publication left behind, and
/// write any apply record that an earlier application left waiting.
///
/// The lock is on the store folder itself, so no lock file is added to it. It does not wait: a
/// second writer is refused.
pub(crate) fn lock_store(store: &Path) -> Result<StoreLock> {
    std::fs::create_dir_all(store).with_context(|| store.display().to_string())?;
    let held = File::open(store).with_context(|| store.display().to_string())?;
    match held.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => bail!(
            "another publication holds the lock on {}; run the command again when it ends",
            store.display()
        ),
        Err(TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("cannot lock {}", store.display()));
        }
    }
    let lock = StoreLock {
        held,
        store: store.to_path_buf(),
    };
    recover(store)?;
    record::settle(store)?;
    Ok(lock)
}

/// Recover an interrupted publication, for a command that reads before it locks.
pub(super) fn recover_pending(store: &Path) -> Result<()> {
    if exists(&store.join(JOURNAL))? || exists(&record::pending_path(store))? {
        drop(lock_store(store)?);
    }
    Ok(())
}

/// A revision id as the store writes it.
pub(super) fn is_revision(rev: &str) -> bool {
    rev.len() == 16 && rev.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The identity of a folder that need not exist yet: what exists is made canonical, so that
/// links and `..` cannot give one folder two names.
pub(super) fn resolve(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path).with_context(|| path.display().to_string())?;
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            // `out` is canonical or does not exist, so its parent is the one by name.
            Component::ParentDir => {
                out.pop();
            }
            part => {
                out.push(part);
                if is_reachable(&out)? {
                    out = out
                        .canonicalize()
                        .with_context(|| format!("cannot resolve {}", out.display()))?;
                }
            }
        }
    }
    Ok(out)
}

/// Refuse any two resolved folders that are the same or where one lies within the other.
pub(super) fn disjoint(folders: &[(&str, &Path)]) -> Result<()> {
    for (i, (a_name, a)) in folders.iter().enumerate() {
        for (b_name, b) in &folders[i + 1..] {
            if a.starts_with(b) || b.starts_with(a) {
                bail!(
                    "{a_name} and {b_name} must be disjoint folders: {} and {}",
                    a.display(),
                    b.display()
                );
            }
        }
    }
    Ok(())
}

/// Copy a folder and everything in it, following links.
pub(super) fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    copy(source, destination, true)
}

/// Copy a folder and everything in it, keeping links as links.
pub(super) fn mirror_tree(source: &Path, destination: &Path) -> Result<()> {
    copy(source, destination, false)
}

fn copy(source: &Path, destination: &Path, follow: bool) -> Result<()> {
    std::fs::create_dir_all(destination).with_context(|| destination.display().to_string())?;
    for entry in std::fs::read_dir(source).with_context(|| source.display().to_string())? {
        let entry = entry?;
        let (from, to) = (entry.path(), destination.join(entry.file_name()));
        if !follow && entry.file_type()?.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&from)?, &to)
                .with_context(|| to.display().to_string())?;
        } else if from.is_dir() {
            copy(&from, &to, follow)?;
        } else {
            std::fs::copy(&from, &to).with_context(|| from.display().to_string())?;
        }
    }
    let permissions = std::fs::metadata(source)?.permissions();
    std::fs::set_permissions(destination, permissions)?;
    Ok(())
}

/// What to publish. All paths are resolved.
pub(super) struct Plan {
    pub store: PathBuf,
    /// Staged folder and the folder it replaces, in order.
    pub folders: Vec<(PathBuf, PathBuf)>,
    /// A new revision and the staged folder that holds it.
    pub revision: Option<(String, PathBuf)>,
    /// The `HEAD` this publication was built on, and the one it leaves. `None` leaves it alone.
    pub head: Option<(String, String)>,
    /// Revisions that this publication replaces, removed after the commit.
    pub obsolete: Vec<Obsolete>,
    /// The destination in `folders` whose records, as they were, show who created `obsolete`.
    pub run: Option<PathBuf>,
}

/// A revision to remove, with what made it removable, so that a later recovery can check again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Obsolete {
    pub revision: String,
    /// The revision it was built on, or [`NO_REVISION`].
    pub parent: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Folder {
    destination: PathBuf,
    holder: PathBuf,
    existed: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    id: String,
    folders: Vec<Folder>,
    revision: Option<String>,
    head: Option<(String, String)>,
    obsolete: Vec<Obsolete>,
    #[serde(default)]
    run: Option<PathBuf>,
    committed: bool,
}

/// One change to the file system. The steps are separate so that a test can stop between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Stage,
    Revision,
    Prepare(usize),
    Backup(usize),
    Install(usize),
    Head,
    Commit,
}

struct Transaction<'a> {
    plan: &'a Plan,
    journal: Journal,
}

fn holder_of(destination: &Path, id: &str) -> Result<PathBuf> {
    let (Some(parent), Some(name)) = (destination.parent(), destination.file_name()) else {
        bail!("{} cannot be replaced", destination.display());
    };
    Ok(parent.join(format!(".{}-publish-{id}", name.to_string_lossy())))
}

fn staging_of(store: &Path, id: &str) -> PathBuf {
    store.join(format!("tmp-publish-{id}"))
}

/// Whether something is at `path`. Failing to find out is an error, never an absence.
pub(super) fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot inspect {}", path.display())),
    }
}

/// [`exists`] for a path that is about to be read or published to, where nothing can be below a
/// plain file and publishing there fails anyway. Recovery uses [`exists`], which refuses that.
pub(super) fn is_reachable(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotADirectory => Ok(false),
        _ => exists(path),
    }
}

/// Whether `folder` carries the mark of transaction `id`.
fn marked(folder: &Path, id: &str) -> Result<bool> {
    let marker = folder.join(MARKER);
    match std::fs::read_to_string(&marker) {
        Ok(text) => Ok(text == id),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot inspect {}", marker.display())),
    }
}

fn make_marked(folder: &Path, id: &str) -> Result<()> {
    std::fs::create_dir(folder).with_context(|| folder.display().to_string())?;
    write_atomic(&folder.join(MARKER), id.as_bytes())
}

fn rename(from: &Path, to: &Path) -> Result<()> {
    std::fs::rename(from, to)
        .with_context(|| format!("cannot move {} to {}", from.display(), to.display()))
}

/// Treat what is already gone as done.
fn gone(result: std::io::Result<()>, path: &Path) -> Result<()> {
    match result {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| path.display().to_string())
        }
        _ => Ok(()),
    }
}

/// Remove everything in `folder` except its mark.
fn empty_but_mark(folder: &Path) -> Result<()> {
    let entries = match std::fs::read_dir(folder) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        other => other.with_context(|| folder.display().to_string())?,
    };
    for entry in entries {
        let entry = entry.with_context(|| folder.display().to_string())?;
        let path = entry.path();
        if entry.file_name() == MARKER {
            continue;
        }
        if entry.file_type()?.is_dir() {
            gone(std::fs::remove_dir_all(&path), &path)?;
        } else {
            gone(std::fs::remove_file(&path), &path)?;
        }
    }
    Ok(())
}

/// Remove a folder, its mark last: a removal cut short anywhere leaves either the mark that says
/// whose the folder is, or an empty folder.
fn remove_folder(folder: &Path) -> Result<()> {
    empty_but_mark(folder)?;
    let marker = folder.join(MARKER);
    gone(std::fs::remove_file(&marker), &marker)?;
    gone(std::fs::remove_dir(folder), folder)
}

/// Remove a folder that transaction `id` made, if it is there. One that holds something but not
/// the mark is left as it is and reported: it is not known to be safe to delete, or to be done.
fn release(folder: &Path, id: &str) -> Result<()> {
    if !exists(folder)? {
        return Ok(());
    }
    if marked(folder, id)? {
        return remove_folder(folder);
    }
    std::fs::remove_dir(folder).with_context(|| {
        format!(
            "{} does not carry the mark of this publication: reconcile it by hand",
            folder.display()
        )
    })
}

fn write_head(store: &Path, rev: &str) -> Result<()> {
    let path = store.join("HEAD");
    if rev != NO_REVISION {
        return write_atomic(&path, format!("{rev}\n").as_bytes());
    }
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| path.display().to_string())
        }
        _ => Ok(()),
    }
}

impl<'a> Transaction<'a> {
    /// Check that the store is still where the plan started, and write the journal.
    fn begin(plan: &'a Plan) -> Result<Self> {
        if let Some((from, _)) = &plan.head {
            let current = head(&plan.store)?;
            if current != *from {
                bail!(
                    "store HEAD moved from {from} to {current} while this publication was built; nothing was changed"
                );
            }
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = format!("{nanos:x}-{:x}", std::process::id());
        let folders = plan
            .folders
            .iter()
            .map(|(_, destination)| {
                Ok(Folder {
                    destination: destination.clone(),
                    holder: holder_of(destination, &id)?,
                    existed: exists(destination)?,
                })
            })
            .collect::<Result<_>>()?;
        let transaction = Self {
            plan,
            journal: Journal {
                id,
                folders,
                revision: plan.revision.as_ref().map(|(rev, _)| rev.clone()),
                head: plan.head.clone(),
                obsolete: plan.obsolete.clone(),
                run: plan.run.clone(),
                committed: false,
            },
        };
        write_json(&plan.store.join(JOURNAL), &transaction.journal)?;
        Ok(transaction)
    }

    fn steps(&self) -> Vec<Step> {
        let mut steps = vec![Step::Stage, Step::Revision];
        for i in 0..self.journal.folders.len() {
            steps.extend([Step::Prepare(i), Step::Backup(i), Step::Install(i)]);
        }
        steps.extend([Step::Head, Step::Commit]);
        steps
    }

    fn run(&mut self, step: Step) -> Result<()> {
        let store = &self.plan.store;
        let id = self.journal.id.clone();
        match step {
            Step::Stage => make_marked(&staging_of(store, &id), &id),
            Step::Revision => {
                let Some((rev, source)) = &self.plan.revision else {
                    return Ok(());
                };
                let copy = staging_of(store, &id).join(rev);
                copy_tree(source, &copy)?;
                // Moves with the folder, so it shows which transaction installed it. It is
                // not one of the files that make up the revision id.
                write_atomic(&copy.join(MARKER), id.as_bytes())?;
                std::fs::create_dir_all(store.join("revs"))?;
                rename(&copy, &store.join("revs").join(rev))
            }
            Step::Prepare(i) => {
                let folder = &self.journal.folders[i];
                if let Some(parent) = folder.holder.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| parent.display().to_string())?;
                }
                make_marked(&folder.holder, &id)?;
                mirror_tree(&self.plan.folders[i].0, &folder.holder.join("prepared"))?;
                write_atomic(&folder.holder.join(READY), b"")
            }
            Step::Backup(i) => {
                let folder = &self.journal.folders[i];
                if folder.existed {
                    rename(&folder.destination, &folder.holder.join("backup"))
                } else if exists(&folder.destination)? {
                    bail!(
                        "{} appeared during publication",
                        folder.destination.display()
                    )
                } else {
                    Ok(())
                }
            }
            Step::Install(i) => {
                let folder = &self.journal.folders[i];
                rename(&folder.holder.join("prepared"), &folder.destination)
            }
            Step::Head => match &self.journal.head {
                Some((_, to)) => write_head(store, to),
                None => Ok(()),
            },
            Step::Commit => {
                self.journal.committed = true;
                let written = write_json(&store.join(JOURNAL), &self.journal);
                if written.is_err() {
                    self.journal.committed = false;
                }
                written
            }
        }
    }
}

/// Put one folder back as it was. Safe to repeat.
fn restore(folder: &Folder, id: &str) -> Result<()> {
    let Folder {
        destination,
        holder,
        existed,
    } = folder;
    let lost = || {
        anyhow!(
            "{} is missing and its backup is not in {}",
            destination.display(),
            holder.display()
        )
    };
    if !marked(holder, id)? {
        // Never prepared, so never moved.
        if exists(&holder.join("backup"))? {
            bail!(
                "{} holds a backup but not the mark of this publication",
                holder.display()
            );
        }
        return if *existed && !exists(destination)? {
            Err(lost())
        } else {
            Ok(())
        };
    }
    let (backup, prepared, discarded) = (
        holder.join("backup"),
        holder.join("prepared"),
        holder.join("discarded"),
    );
    if exists(&backup)? {
        if exists(destination)? {
            if exists(&prepared)? {
                bail!(
                    "{} was created by something else during publication",
                    destination.display()
                );
            }
            rename(destination, &discarded)?;
        }
        rename(&backup, destination)
    } else if *existed {
        exists(destination)?.then_some(()).ok_or_else(lost)
    } else if exists(&holder.join(READY))? && !exists(&prepared)? && exists(destination)? {
        rename(destination, &discarded)
    } else {
        Ok(())
    }
}

/// Undo an uncommitted publication. On any failure the journal and every backup stay.
fn roll_back(store: &Path, journal: &Journal) -> Result<()> {
    let id = &journal.id;
    if let Some((from, to)) = &journal.head {
        let current = head(store)?;
        if current != *from && current != *to {
            bail!("store HEAD is {current}, neither {from} nor {to}: reconcile by hand");
        }
    }
    for folder in journal.folders.iter().rev() {
        restore(folder, id)?;
    }
    if let Some((from, to)) = &journal.head
        && from != to
        && head(store)? == *to
    {
        write_head(store, from)?;
    }
    let staging = staging_of(store, id);
    // Only a revision that this transaction installed: one that was there already, whatever
    // the journal says, does not carry its mark.
    if let Some(rev) = &journal.revision {
        let installed = store.join("revs").join(rev);
        if marked(&installed, id)? && head(store)? != *rev {
            discard(&installed, &staging.join(format!("removed-{rev}")))?;
        }
    }
    for folder in &journal.folders {
        if marked(&folder.holder, id)? {
            remove_folder(&folder.holder)?;
        }
    }
    remove_folder(&staging)?;
    let path = store.join(JOURNAL);
    std::fs::remove_file(&path).with_context(|| path.display().to_string())
}

/// Remove a revision. It is moved out of the store first, so that a removal cut short leaves no
/// partial revision.
fn discard(revision: &Path, aside: &Path) -> Result<()> {
    rename(revision, aside)?;
    remove_folder(aside)
}

/// Take the transaction's mark off the revision that a committed publication installed.
fn unmark(store: &Path, journal: &Journal) -> Result<()> {
    let Some(rev) = &journal.revision else {
        return Ok(());
    };
    let folder = store.join("revs").join(rev);
    if !marked(&folder, &journal.id)? {
        return Ok(());
    }
    let marker = folder.join(MARKER);
    std::fs::remove_file(&marker).with_context(|| marker.display().to_string())
}

/// Remove one revision that the committed publication replaced, if the store is still as that
/// publication left it and the revision is still the one it was entitled to remove.
fn remove_obsolete(store: &Path, journal: &Journal, old: &Obsolete) -> Result<()> {
    let Obsolete { revision, parent } = old;
    let folder = store.join("revs").join(revision);
    if !exists(&folder)? {
        return Ok(());
    }
    let keep = |why: String| anyhow!("revision {revision} is kept: {why}");
    let Some((_, committed)) = &journal.head else {
        return Err(keep("the journal records no HEAD".to_string()));
    };
    let current = head(store)?;
    if current != *committed {
        return Err(keep(format!(
            "store HEAD is {current}, not the {committed} that was committed"
        )));
    }
    restore_empty_folders(store)?;
    let revisions = Store::open(store);
    revisions
        .load(revision)
        .with_context(|| keep("it is not intact".to_string()))?;
    let found = revisions.parent(revision)?;
    if found.as_deref().unwrap_or(NO_REVISION) != parent {
        return Err(keep(format!("it is no longer a child of {parent}")));
    }
    // The journal only nominates it. The run's own records, as they were before this
    // publication replaced them, must show that the run created it.
    let was = journal
        .folders
        .iter()
        .find(|f| journal.run.as_ref() == Some(&f.destination))
        .ok_or_else(|| keep("the journal names no run folder".to_string()))?;
    if !(marked(&was.holder, &journal.id)?
        && created_by_run(&was.holder.join("backup"), parent, revision)?)
    {
        return Err(keep(format!(
            "cannot show that this run created it: the run as it was in {} does not record it",
            was.holder.display()
        )));
    }
    // Neither HEAD nor anything else may be built on it.
    if current == *revision {
        return Err(keep("it is HEAD".to_string()));
    }
    for other in std::fs::read_dir(store.join("revs"))? {
        let link = other?.path().join("PARENT");
        if is_reachable(&link)? && std::fs::read_to_string(&link)?.trim() == revision {
            return Err(keep("another revision is built on it".to_string()));
        }
    }
    let aside = staging_of(store, &journal.id).join(format!("obsolete-{revision}"));
    discard(&folder, &aside)
}

/// Remove what a committed publication replaced. Returns what could not be removed; while
/// anything is left the journal stays, so a later command tries again.
fn finish(store: &Path, journal: &Journal) -> Vec<String> {
    let id = &journal.id;
    let staging = staging_of(store, id);
    let mut pending = Vec::new();
    let mut note = |result: Result<()>| {
        pending.extend(result.err().map(|e| format!("{e:#}")));
    };
    note(unmark(store, journal));
    // The run as it was is the evidence for every removal, so it outlasts any that is pending.
    let mut evidence_needed = false;
    match marked(&staging, id) {
        Ok(true) => {
            for old in &journal.obsolete {
                let removed = remove_obsolete(store, journal, old);
                evidence_needed |= removed.is_err();
                note(removed);
            }
        }
        // Without the staging folder nothing is removed, and nothing outstanding is forgotten.
        Ok(false) => {
            for Obsolete { revision, .. } in &journal.obsolete {
                let outstanding = exists(&store.join("revs").join(revision));
                if !matches!(outstanding, Ok(false)) {
                    evidence_needed = true;
                    note(outstanding.and_then(|_| {
                        Err(anyhow!(
                            "revision {revision} is kept: {} does not carry the mark of this publication",
                            staging.display()
                        ))
                    }));
                }
            }
        }
        Err(e) => {
            evidence_needed = !journal.obsolete.is_empty();
            note(Err(e));
        }
    }
    for folder in &journal.folders {
        if evidence_needed && journal.run.as_ref() == Some(&folder.destination) {
            continue;
        }
        note(release(&folder.holder, id));
    }
    if pending.is_empty() {
        let close = || -> Result<()> {
            release(&staging, id)?;
            let path = store.join(JOURNAL);
            std::fs::remove_file(&path).with_context(|| path.display().to_string())
        };
        pending.extend(close().err().map(|e| format!("{e:#}")));
    }
    pending
}

/// A journal is only followed when it names things a publication could have made.
fn read_journal(path: &Path) -> Result<Journal> {
    let journal: Journal =
        serde_json::from_value(read_json(path)?).with_context(|| path.display().to_string())?;
    let id = &journal.id;
    let plain_id = !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    let revision = |r: &String| is_revision(r);
    let at = |r: &String| r == NO_REVISION || is_revision(r);
    let sound = plain_id
        && journal
            .folders
            .iter()
            .all(|f| holder_of(&f.destination, id).is_ok_and(|h| h == f.holder))
        && journal.revision.iter().all(revision)
        && journal
            .obsolete
            .iter()
            .all(|o| revision(&o.revision) && at(&o.parent))
        && journal.head.iter().all(|(from, to)| at(from) && at(to))
        && journal
            .run
            .iter()
            .all(|run| journal.folders.iter().any(|f| f.destination == *run));
    if !sound {
        bail!(
            "{} is not a publication journal that can be trusted",
            path.display()
        );
    }
    Ok(journal)
}

/// Roll back or finish an interrupted publication. The caller holds the lock.
fn recover(store: &Path) -> Result<()> {
    let path = store.join(JOURNAL);
    if !exists(&path)? {
        return Ok(());
    }
    let journal = read_journal(&path)?;
    let explain = || {
        let kept: Vec<String> = journal
            .folders
            .iter()
            .map(|f| f.holder.display().to_string())
            .collect();
        format!(
            "an earlier publication could not be recovered; see {} and {}",
            path.display(),
            kept.join(", ")
        )
    };
    if !journal.committed {
        return roll_back(store, &journal).with_context(explain);
    }
    let pending = finish(store, &journal);
    if !pending.is_empty() {
        bail!(
            "the last publication is committed but its cleanup is still pending ({}); clear the cause, or reconcile by hand and then delete {}",
            pending.join("; "),
            path.display()
        );
    }
    Ok(())
}

/// Publish a plan. The caller holds the lock.
///
/// An error means nothing was changed, or says where the backups are. Success means committed;
/// the value lists any cleanup that is still pending.
pub(super) fn publish(plan: &Plan) -> Result<Vec<String>> {
    let mut transaction =
        Transaction::begin(plan).context("publishing failed; nothing was changed")?;
    for step in transaction.steps() {
        if let Err(error) = transaction.run(step) {
            return Err(match roll_back(&plan.store, &transaction.journal) {
                Ok(()) => error.context("publishing failed; nothing was changed"),
                Err(problem) => error.context(format!(
                    "publishing failed and undoing it failed: {problem:#}; the backups are kept, see {}",
                    plan.store.join(JOURNAL).display()
                )),
            });
        }
    }
    Ok(finish(&plan.store, &transaction.journal))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use terraphim_librarian::Layer;

    use super::*;

    /// A real revision in `store` with no parent, holding one class. `HEAD` is left unset.
    fn commit(store: &Path, class: &str) -> String {
        let mut layer = Layer::default();
        layer.data.classes.insert(class.into(), "c".into());
        let rev = Store::open(store).commit(None, &layer).unwrap();
        std::fs::remove_file(store.join("HEAD")).unwrap();
        rev
    }

    /// Every file and folder below `dir`.
    fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.insert(path.clone(), Vec::new());
                out.extend(tree(&path));
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
        out
    }

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A store at one revision, two live folders, and a plan that replaces all of it by a
    /// sibling revision, as a rebuild from the same base does.
    fn fixture(dir: &Path) -> Plan {
        let store = dir.join("store");
        let old = commit(&store, "old");
        put(&store.join("HEAD"), &format!("{old}\n"));
        let elsewhere = dir.join("staged/built");
        let new = commit(&elsewhere, "new");
        put(&dir.join("out/note.md"), "old export");
        put(&dir.join("run/state.json"), "old run");
        record(&dir.join("run"), &old);
        put(&dir.join("staged/out/note.md"), "new export");
        put(&dir.join("staged/run/state.json"), "new run");
        Plan {
            store,
            folders: vec![
                (dir.join("staged/out"), dir.join("out")),
                (dir.join("staged/run"), dir.join("run")),
            ],
            revision: Some((new.clone(), elsewhere.join("revs").join(&new))),
            head: Some((old.clone(), new)),
            obsolete: vec![Obsolete {
                revision: old,
                parent: NO_REVISION.to_string(),
            }],
            run: Some(dir.join("run")),
        }
    }

    /// The records by which the run in `run` shows that it created `revision`, with no parent.
    fn record(run: &Path, revision: &str) {
        let state = serde_json::json!({"base_rev": NO_REVISION, "applied_rev": revision});
        put(&run.join("pr-state.json"), &state.to_string());
        let line = serde_json::json!({"at": "2099-01-02T00:00:00Z", "from": NO_REVISION,
                                      "to": revision, "applied": []});
        put(&run.join("applied.jsonl"), &format!("{line}\n"));
    }

    fn old_of(plan: &Plan) -> PathBuf {
        plan.store.join("revs").join(&plan.obsolete[0].revision)
    }

    fn new_of(plan: &Plan) -> &str {
        &plan.revision.as_ref().unwrap().0
    }

    /// A publication cut short just after its commit mark.
    fn committed(plan: &Plan) -> Transaction<'_> {
        let mut transaction = interrupted(plan, Step::Commit);
        transaction.run(Step::Commit).unwrap();
        transaction
    }

    /// Run the real steps before `stop` and then abandon the transaction, as a crash would.
    fn interrupted<'a>(plan: &'a Plan, stop: Step) -> Transaction<'a> {
        let mut transaction = Transaction::begin(plan).unwrap();
        for step in transaction.steps() {
            if step == stop {
                break;
            }
            transaction.run(step).unwrap();
        }
        transaction
    }

    #[test]
    fn an_interruption_before_every_step_is_rolled_back_exactly() {
        let steps = {
            let dir = tempfile::tempdir().unwrap();
            let plan = fixture(dir.path());
            Transaction::begin(&plan).unwrap().steps()
        };
        assert_eq!(steps.len(), 10);
        for stop in steps {
            let dir = tempfile::tempdir().unwrap();
            let plan = fixture(dir.path());
            let before = tree(dir.path());
            interrupted(&plan, stop);
            drop(lock_store(&plan.store).unwrap());
            assert_eq!(tree(dir.path()), before, "stopped before {stop:?}");
        }
    }

    #[test]
    fn a_folder_that_did_not_exist_is_removed_again() {
        for stop in [
            Step::Backup(0),
            Step::Install(0),
            Step::Prepare(1),
            Step::Head,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let plan = fixture(dir.path());
            std::fs::remove_dir_all(dir.path().join("out")).unwrap();
            let before = tree(dir.path());
            interrupted(&plan, stop);
            drop(lock_store(&plan.store).unwrap());
            assert_eq!(tree(dir.path()), before, "stopped before {stop:?}");
        }
    }

    #[test]
    fn an_interruption_after_the_commit_is_finished() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        committed(&plan);
        drop(lock_store(&plan.store).unwrap());
        assert_eq!(head(&plan.store).unwrap(), new_of(&plan));
        assert!(!old_of(&plan).exists());
        assert!(!plan.store.join(JOURNAL).exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("run/state.json")).unwrap(),
            "new run"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn a_published_plan_leaves_no_holders() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        assert_eq!(publish(&plan).unwrap(), Vec::<String>::new());
        assert_eq!(head(&plan.store).unwrap(), new_of(&plan));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
        assert_eq!(std::fs::read_dir(&plan.store).unwrap().count(), 2);
    }

    #[test]
    fn a_failure_after_the_export_is_replaced_restores_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut plan = fixture(dir.path());
        plan.folders[1].0 = dir.path().join("staged/absent");
        let before = tree(dir.path());
        let error = format!("{:#}", publish(&plan).unwrap_err());
        assert!(error.contains("nothing was changed"), "{error}");
        assert_eq!(tree(dir.path()), before);
    }

    #[test]
    fn a_failed_head_update_restores_both_folders_and_the_revision() {
        let dir = tempfile::tempdir().unwrap();
        let mut plan = fixture(dir.path());
        std::fs::remove_file(plan.store.join("HEAD")).unwrap();
        plan.head = Some((NO_REVISION.to_string(), new_of(&plan).to_string()));
        let mut transaction = interrupted(&plan, Step::Head);
        // A folder where `HEAD` goes makes the last rename fail.
        let blocked = plan.store.join("HEAD");
        put(&blocked.join("full"), "");
        assert!(transaction.run(Step::Head).is_err());
        std::fs::remove_dir_all(&blocked).unwrap();
        roll_back(&plan.store, &transaction.journal).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("out/note.md")).unwrap(),
            "old export"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("run/state.json")).unwrap(),
            "old run"
        );
        assert!(!plan.store.join("revs").join(new_of(&plan)).exists());
        assert!(!plan.store.join(JOURNAL).exists());
    }

    #[test]
    fn a_failed_rollback_keeps_every_backup_until_it_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let before = tree(dir.path());
        let journal = interrupted(&plan, Step::Head).journal;
        // The first rename of the rollback cannot replace a folder that holds something.
        let holder = journal.folders[1].holder.clone();
        put(&holder.join("discarded/full"), "");
        let error = format!("{:#}", lock_store(&plan.store).err().unwrap());
        assert!(error.contains(holder.to_str().unwrap()), "{error}");
        assert_eq!(
            std::fs::read_to_string(holder.join("backup/state.json")).unwrap(),
            "old run"
        );
        assert!(journal.folders[0].holder.join("backup/note.md").is_file());
        assert!(plan.store.join(JOURNAL).is_file());

        std::fs::remove_dir_all(holder.join("discarded")).unwrap();
        drop(lock_store(&plan.store).unwrap());
        assert_eq!(tree(dir.path()), before);
    }

    #[test]
    fn a_cleanup_failure_after_the_commit_reports_pending_work() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let transaction = committed(&plan);
        // A file where the obsolete revision folder was cannot be removed as a folder.
        let old = old_of(&plan);
        std::fs::remove_dir_all(&old).unwrap();
        put(&old, "in the way");
        let pending = finish(&plan.store, &transaction.journal);
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert_eq!(head(&plan.store).unwrap(), new_of(&plan));
        let error = format!("{:#}", lock_store(&plan.store).err().unwrap());
        assert!(
            error.contains("committed but its cleanup is still pending"),
            "{error}"
        );
        std::fs::remove_file(&old).unwrap();
        drop(lock_store(&plan.store).unwrap());
        assert!(!plan.store.join(JOURNAL).exists());
    }

    /// Put a plain file where a folder was, so that nothing below it can be inspected. This
    /// fails for every user, unlike a permission.
    fn obstruct(folder: &Path) -> PathBuf {
        let aside = folder.with_extension("aside");
        std::fs::rename(folder, &aside).unwrap();
        std::fs::write(folder, "in the way").unwrap();
        aside
    }

    fn clear(folder: &Path, aside: &Path) {
        std::fs::remove_file(folder).unwrap();
        std::fs::rename(aside, folder).unwrap();
    }

    #[test]
    fn a_holder_that_cannot_be_inspected_stops_recovery() {
        for stop in [Step::Install(0), Step::Backup(1), Step::Head] {
            let dir = tempfile::tempdir().unwrap();
            let plan = fixture(dir.path());
            let before = tree(dir.path());
            let journal = interrupted(&plan, stop).journal;
            let holder = journal.folders[0].holder.clone();
            let aside = obstruct(&holder);
            let error = format!("{:#}", lock_store(&plan.store).err().unwrap());
            assert!(error.contains("cannot inspect"), "{stop:?}: {error}");
            assert!(plan.store.join(JOURNAL).is_file(), "{stop:?}");
            assert_eq!(
                std::fs::read_to_string(aside.join("backup/note.md")).unwrap(),
                "old export"
            );
            clear(&holder, &aside);
            drop(lock_store(&plan.store).unwrap());
            assert_eq!(tree(dir.path()), before, "{stop:?}");
        }
    }

    #[test]
    fn a_holder_that_cannot_be_inspected_leaves_cleanup_pending() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let transaction = committed(&plan);
        let holder = transaction.journal.folders[1].holder.clone();
        let aside = obstruct(&holder);
        let pending = finish(&plan.store, &transaction.journal);
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert!(pending[0].contains("cannot inspect"), "{pending:?}");
        assert!(plan.store.join(JOURNAL).is_file());
        clear(&holder, &aside);
        drop(lock_store(&plan.store).unwrap());
        assert!(!holder.exists() && !plan.store.join(JOURNAL).exists());
    }

    /// As a recursive removal that reached the mark first and was then cut short leaves it: the
    /// holder and its backup are there, and nothing shows whose they are.
    #[test]
    fn a_holder_that_lost_its_mark_is_not_abandoned() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let journal = committed(&plan).journal;
        let holder = journal.folders[0].holder.clone();
        std::fs::remove_file(holder.join(MARKER)).unwrap();
        for attempt in 0..2 {
            let error = format!("{:#}", lock_store(&plan.store).err().unwrap());
            assert!(error.contains("does not carry"), "{attempt}: {error}");
            assert!(error.contains(holder.to_str().unwrap()), "{error}");
            assert!(holder.join("backup/note.md").is_file(), "{attempt}");
            assert!(plan.store.join(JOURNAL).is_file(), "{attempt}");
        }
        put(&holder.join(MARKER), &journal.id);
        drop(lock_store(&plan.store).unwrap());
        assert!(!holder.exists() && !plan.store.join(JOURNAL).exists());
    }

    /// A removal cut short between the mark and the folder itself leaves nothing to lose.
    #[test]
    fn an_empty_holder_without_its_mark_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let journal = committed(&plan).journal;
        let holder = &journal.folders[0].holder;
        std::fs::remove_dir_all(holder).unwrap();
        std::fs::create_dir(holder).unwrap();
        drop(lock_store(&plan.store).unwrap());
        assert!(!holder.exists() && !plan.store.join(JOURNAL).exists());
    }

    #[test]
    fn a_folder_loses_its_mark_only_after_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let journal = committed(&plan).journal;
        let holder = &journal.folders[0].holder;
        empty_but_mark(holder).unwrap();
        assert!(marked(holder, &journal.id).unwrap());
        assert_eq!(std::fs::read_dir(holder).unwrap().count(), 1);
        // A removal cut short there is finished by the next command.
        drop(lock_store(&plan.store).unwrap());
        assert!(!holder.exists() && !plan.store.join(JOURNAL).exists());
    }

    #[test]
    fn a_staging_folder_without_its_mark_does_not_pass_over_old_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let journal = committed(&plan).journal;
        let staging = staging_of(&plan.store, &journal.id);
        std::fs::remove_file(staging.join(MARKER)).unwrap();
        for attempt in 0..2 {
            let error = format!("{:#}", lock_store(&plan.store).err().unwrap());
            assert!(error.contains("is kept"), "{attempt}: {error}");
            assert!(old_of(&plan).is_dir(), "{attempt}");
            assert!(plan.store.join(JOURNAL).is_file(), "{attempt}");
            let was = journal.folders[1].holder.join("backup/applied.jsonl");
            assert!(was.is_file(), "{attempt}");
        }
        put(&staging.join(MARKER), &journal.id);
        drop(lock_store(&plan.store).unwrap());
        assert!(!old_of(&plan).exists() && !plan.store.join(JOURNAL).exists());
    }

    #[test]
    fn only_a_missing_entry_counts_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        put(&dir.path().join("file"), "");
        assert!(exists(&dir.path().join("file")).unwrap());
        assert!(!exists(&dir.path().join("absent")).unwrap());
        assert!(exists(&dir.path().join("file/below")).is_err());
        assert!(marked(&dir.path().join("file"), "a").is_err());
        assert!(!marked(&dir.path().join("absent"), "a").unwrap());
    }

    /// Recovery of a committed publication whose store was changed since: the old revision
    /// stays, the journal stays, and the backups that the store does not bear on are removed.
    fn kept(change: impl FnOnce(&Plan), reason: &str) {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let journal = committed(&plan).journal;
        change(&plan);
        let mut before = tree(&plan.store.join("revs"));
        // Cleanup still takes the publication's mark off what it installed.
        before.retain(|path, _| !path.ends_with(MARKER));
        let error = format!("{:#}", lock_store(&plan.store).err().unwrap());
        assert!(error.contains(reason), "{error}");
        assert_eq!(tree(&plan.store.join("revs")), before);
        assert!(plan.store.join(JOURNAL).is_file());
        // The export's backup goes; the run as it was stays as the evidence for a retry.
        assert!(!journal.folders[0].holder.exists());
        let was = journal.folders[1].holder.join("backup/applied.jsonl");
        assert!(was.is_file());
    }

    #[test]
    fn a_store_changed_since_the_commit_loses_no_revision() {
        kept(
            |plan| {
                let head = format!("{}\n", plan.obsolete[0].revision);
                put(&plan.store.join("HEAD"), &head);
            },
            "not the",
        );
        kept(
            |plan| put(&old_of(plan).join("layer.yaml"), "changed"),
            "it is not intact",
        );
        kept(
            |plan| {
                let child = plan.store.join("revs/cccccccccccccccc");
                std::fs::create_dir_all(child.join("concepts")).unwrap();
                put(
                    &child.join("PARENT"),
                    &format!("{}\n", plan.obsolete[0].revision),
                );
            },
            "another revision is built on it",
        );
    }

    #[test]
    fn a_stray_file_among_the_revisions_does_not_stop_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let journal = committed(&plan).journal;
        put(&plan.store.join("revs/.DS_Store"), "");
        assert_eq!(finish(&plan.store, &journal), Vec::<String>::new());
        assert!(!old_of(&plan).exists() && !plan.store.join(JOURNAL).exists());
    }

    #[test]
    fn a_journal_that_names_the_wrong_parent_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let mut journal = committed(&plan).journal;
        journal.obsolete[0].parent = "cccccccccccccccc".to_string();
        let pending = finish(&plan.store, &journal);
        assert!(pending[0].contains("no longer a child"), "{pending:?}");
        assert!(old_of(&plan).is_dir());
    }

    #[test]
    fn a_revision_that_was_already_there_survives_rollback() {
        // As when the look for it failed, and the plan took it to be new.
        for stop in [Step::Revision, Step::Prepare(0), Step::Head, Step::Commit] {
            let dir = tempfile::tempdir().unwrap();
            let mut plan = fixture(dir.path());
            let (rev, source) = plan.revision.clone().unwrap();
            let present = plan.store.join("revs").join(&rev);
            copy_tree(&source, &present).unwrap();
            let before = tree(dir.path());
            if stop == Step::Revision {
                interrupted(&plan, stop);
                drop(lock_store(&plan.store).unwrap());
            } else {
                // The install itself cannot replace it, so nothing past it runs.
                plan.obsolete.clear();
                let error = format!("{:#}", publish(&plan).unwrap_err());
                assert!(error.contains("nothing was changed"), "{error}");
            }
            assert_eq!(tree(dir.path()), before, "stopped before {stop:?}");
        }
    }

    #[test]
    fn a_publication_leaves_no_mark_in_the_revision_it_installs() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        publish(&plan).unwrap();
        let installed = plan.store.join("revs").join(new_of(&plan));
        assert!(!installed.join(MARKER).exists());
        Store::open(&plan.store).load(new_of(&plan)).unwrap();
    }

    #[test]
    fn a_journal_that_names_an_unrelated_sibling_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        // Intact, with the same parent, nothing built on it, and no record of the run's.
        let head_before = head(&plan.store).unwrap();
        std::fs::remove_file(plan.store.join("HEAD")).unwrap();
        let sibling = commit(&plan.store, "sibling");
        put(&plan.store.join("HEAD"), &format!("{head_before}\n"));
        let mut journal = committed(&plan).journal;
        journal.obsolete[0].revision = sibling.clone();
        write_json(&plan.store.join(JOURNAL), &journal).unwrap();
        let error = format!("{:#}", lock_store(&plan.store).err().unwrap());
        assert!(
            error.contains("cannot show that this run created"),
            "{error}"
        );
        Store::open(&plan.store).load(&sibling).unwrap();
        assert!(plan.store.join(JOURNAL).is_file());
    }

    #[test]
    fn a_revision_is_removed_only_while_the_run_as_it_was_records_it() {
        for missing in ["applied.jsonl", "pr-state.json"] {
            let dir = tempfile::tempdir().unwrap();
            let plan = fixture(dir.path());
            let journal = committed(&plan).journal;
            let kept = journal.folders[1].holder.join("backup").join(missing);
            let text = std::fs::read_to_string(&kept).unwrap();
            std::fs::remove_file(&kept).unwrap();
            let pending = finish(&plan.store, &journal);
            assert!(pending[0].contains("cannot show"), "{missing}: {pending:?}");
            assert!(old_of(&plan).is_dir(), "{missing}");
            // With the record back, the next command finishes the job.
            put(&kept, &text);
            drop(lock_store(&plan.store).unwrap());
            assert!(!old_of(&plan).exists() && !plan.store.join(JOURNAL).exists());
        }
    }

    #[test]
    fn a_head_moved_by_another_writer_is_refused_before_anything_changes() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        put(&plan.store.join("HEAD"), "cccccccccccccccc\n");
        let before = tree(dir.path());
        let error = format!("{:#}", publish(&plan).unwrap_err());
        assert!(error.contains("store HEAD moved"), "{error}");
        assert_eq!(tree(dir.path()), before);
    }

    #[test]
    fn a_second_writer_of_a_store_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock_store(dir.path()).unwrap();
        let error = format!("{:#}", lock_store(dir.path()).err().unwrap());
        assert!(error.contains("another publication holds"), "{error}");
        drop(held);
        lock_store(dir.path()).unwrap();
    }

    #[test]
    fn a_journal_that_points_elsewhere_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let plan = fixture(dir.path());
        let mut journal = interrupted(&plan, Step::Stage).journal;
        journal.folders[0].holder = dir.path().join("staged");
        write_json(&plan.store.join(JOURNAL), &journal).unwrap();
        let before = tree(dir.path());
        let error = format!("{:#}", lock_store(&plan.store).err().unwrap());
        assert!(error.contains("that can be trusted"), "{error}");
        assert_eq!(tree(dir.path()), before);
    }

    #[test]
    fn aliases_and_nesting_are_seen_through() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let real = resolve(&root.join("real/new")).unwrap();
        for alias in ["link/new", "real/x/../new", "link/./new"] {
            assert_eq!(resolve(&root.join(alias)).unwrap(), real, "{alias}");
        }
        std::os::unix::fs::symlink(root.join("gone"), root.join("dangling")).unwrap();
        assert!(resolve(&root.join("dangling/new")).is_err());
        let other = root.join("other");
        for (a, b) in [(&real, &real), (&real, &root), (&root, &real)] {
            assert!(disjoint(&[("a", a), ("b", b)]).is_err(), "{a:?} {b:?}");
        }
        disjoint(&[("a", &real), ("b", &other)]).unwrap();
    }
}
