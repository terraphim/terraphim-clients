//! `check`, `gate` and `apply`, each usable on the live folders or on a staged copy.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tempfile::TempDir;
use terraphim_librarian::files::replace_private;

use super::Ctx;
use super::collect::load_units;
use super::lint::{self, id_of, list, load_proposals};
use super::publish::{StoreLock, lock_store, recover_pending};
use super::sources::{NewsSources, current_layer, head, restore_empty_folders};
use super::text::{write_atomic, write_json};
use super::tools::Tools;
use super::{export, record, render, verify};
use crate::librarian::{self, open};

/// The folders and the proposals file that one step works on.
pub(super) struct Paths {
    pub run: PathBuf,
    pub store: PathBuf,
    pub proposals: PathBuf,
}

impl Ctx<'_> {
    fn paths(&self, proposals: &Path) -> Result<Paths> {
        let store = self.store()?;
        recover_pending(&store)?;
        Ok(Paths {
            run: self.run().to_path_buf(),
            store,
            proposals: proposals.to_path_buf(),
        })
    }
}

/// The units of a run and the vocabulary they are checked against.
pub(super) fn news_sources(ctx: &Ctx<'_>, run: &Path) -> Result<NewsSources> {
    let root = ctx.root()?;
    let units = load_units(run)?.units;
    let tools = Tools::new(&ctx.vocabulary_dirs(&root)?, &root)?;
    Ok(NewsSources::new(units, tools))
}

/// Lint the proposals and write `lint.json`.
fn lint_step(
    ctx: &Ctx<'_>,
    host: &NewsSources,
    paths: &Paths,
) -> Result<(Vec<String>, Vec<String>)> {
    let file = load_proposals(&paths.proposals)?;
    let (errors, warnings) = lint::lint(
        &file,
        &host.units,
        &ctx.setting("roles.json")?,
        &host.tools,
        &current_layer(&paths.store)?,
    )?;
    write_json(
        &paths.run.join("lint.json"),
        &json!({"errors": errors, "warnings": warnings}),
    )?;
    for (kind, lines) in [("ERROR", &errors), ("WARN", &warnings)] {
        for line in lines {
            (ctx.say)(format_args!("{kind}\t{line}"));
        }
    }
    (ctx.say)(format_args!(
        "lint errors {}, warnings {}",
        errors.len(),
        warnings.len()
    ));
    Ok((errors, warnings))
}

/// Lint, then the librarian gate and status; writes `review.md`.
pub(super) fn gate_step(ctx: &Ctx<'_>, host: &NewsSources, paths: &Paths) -> Result<Value> {
    let (errors, _) = lint_step(ctx, host, paths)?;
    host.healthy()?;
    if !errors.is_empty() {
        bail!("fix the lint errors before the gate");
    }
    restore_empty_folders(&paths.store)?;
    let report = librarian::gate(
        host,
        ctx.say,
        &paths.store,
        &paths.proposals,
        &paths.run,
        &|| host.healthy(),
    )?;
    let file = librarian::load(&paths.proposals)?;
    librarian::states(host, ctx.say, &file, &open(&paths.run)?).map_err(|e| anyhow!(e))?;
    render::review_page(&paths.run, &load_proposals(&paths.proposals)?, None)?;
    Ok(report)
}

/// The run's files that decide what is applied, besides the proposals: the units the checks
/// read, then what the states and the gate come from. The last two need not exist.
const DECIDING: [&str; 4] = ["units.json", "human.yaml", "gate.json", "verdicts.jsonl"];

/// The run's list of what a human has yet to decide.
const QUEUE: &str = "human-queue.md";

/// A private copy of everything that decides what is applied. Verification and application both
/// read the copy, so what is applied is exactly what was verified, whatever is written to the
/// run folder meanwhile.
pub(super) struct Snapshot {
    folder: TempDir,
    proposals: PathBuf,
    taken: Vec<Option<Vec<u8>>>,
}

/// The bytes of each deciding file of `live`, in the order of [`DECIDING`], then the proposals.
fn deciding(live: &Paths) -> Result<Vec<Option<Vec<u8>>>> {
    let required = |path: &Path| {
        std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))
    };
    let optional = |path: &Path| match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let [units, others @ ..] = DECIDING.map(|name| live.run.join(name));
    let mut out = vec![Some(required(&units)?)];
    for path in others {
        out.push(optional(&path)?);
    }
    out.push(Some(required(&live.proposals)?));
    Ok(out)
}

impl Snapshot {
    pub(super) fn take(live: &Paths) -> Result<Self> {
        let taken = deciding(live)?;
        let folder = tempfile::Builder::new()
            .prefix("news-librarian-apply-")
            .tempdir()?;
        // Its own folder, so that a proposals file named like a run file cannot replace one.
        let proposals = folder
            .path()
            .join("proposals")
            .join(live.proposals.file_name().unwrap_or_default());
        let targets = DECIDING
            .map(|name| folder.path().join(name))
            .into_iter()
            .chain([proposals.clone()]);
        for (target, bytes) in targets.zip(&taken) {
            if let Some(bytes) = bytes {
                write_atomic(&target, bytes)?;
            }
        }
        Ok(Self {
            folder,
            proposals,
            taken,
        })
    }

    pub(super) fn run(&self) -> &Path {
        self.folder.path()
    }

    /// The paths of the copy, on the live store.
    fn paths(&self, live: &Paths) -> Paths {
        Paths {
            run: self.run().to_path_buf(),
            store: live.store.clone(),
            proposals: self.proposals.clone(),
        }
    }

    /// Put the human queue that the application wrote into the live run.
    ///
    /// A destination that is a link, or that is the apply log under another name, is refused:
    /// writing there could destroy the record. The queue is renamed into place, so nothing is
    /// written through a link that appears after that check.
    fn keep_queue(&self, run: &Path) -> Result<()> {
        let queue = self.run().join(QUEUE);
        if !queue.is_file() {
            return Ok(());
        }
        let target = run.join(QUEUE);
        let cannot = || format!("cannot write the human queue in {}", run.display());
        match std::fs::symlink_metadata(&target) {
            Ok(found) => {
                let is_log = match std::fs::metadata(run.join(record::LOG)) {
                    Ok(log) => (log.dev(), log.ino()) == (found.dev(), found.ino()),
                    Err(e) if e.kind() == ErrorKind::NotFound => false,
                    Err(e) => return Err(e).with_context(cannot),
                };
                if is_log || !found.is_file() || found.nlink() > 1 {
                    bail!(
                        "{}: {} is not a file of its own (a link, a folder or the apply log)",
                        cannot(),
                        target.display()
                    );
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(cannot),
        }
        replace_private(&target, &std::fs::read(&queue)?).with_context(cannot)
    }
}

/// Commit what the copy approves, with the record of it in the live run's `applied.jsonl`.
///
/// The record is written ahead of the commit, so that neither a failure after it nor an
/// interruption can lose it: see [`record`].
fn commit_and_record(
    ctx: &Ctx<'_>,
    host: &NewsSources,
    live: &Paths,
    lock: &StoreLock,
    fixed: &Paths,
) -> Result<Value> {
    let from = head(&live.store)?;
    if let Some(expected) = record::expected(host, &live.store, from, &fixed.proposals, &fixed.run)?
    {
        record::expect(&live.store, &live.run, expected)?;
    }
    let applied = librarian::apply_locked(host, ctx.say, lock, &fixed.proposals, &fixed.run)
        .map_err(|e| host.healthy().err().unwrap_or(e));
    match (applied, record::settle(&live.store)) {
        (applied, Ok(None)) => applied,
        (Ok(reply), Ok(Some(_))) => Ok(reply),
        (Err(error), Ok(Some(revision))) => Err(error.context(format!(
            "revision {revision} is committed and recorded, but the application then failed"
        ))),
        (Ok(_), Err(unrecorded)) => Err(unrecorded),
        (Err(error), Err(unrecorded)) => Err(unrecorded.context(format!("{error:#}"))),
    }
}

/// Apply what was approved, after every approved name has been shown to reach its concept.
///
/// The caller holds `lock` on `live.store` from before `snapshot` was taken, so no cooperating
/// writer can change anything between selection and application. A writer that takes no lock is
/// refused if the run no longer matches the snapshot once it is verified; one that writes after
/// that comparison changes nothing that is applied.
pub(super) fn apply_step(
    ctx: &Ctx<'_>,
    host: &NewsSources,
    live: &Paths,
    lock: &StoreLock,
    snapshot: &Snapshot,
) -> Result<Value> {
    let fixed = snapshot.paths(live);
    let proposals = load_proposals(&fixed.proposals)
        .with_context(|| format!("copied from {}", live.proposals.display()))?;
    restore_empty_folders(&live.store)?;
    let approved = approved_ids(host, &fixed)?;
    if !approved.is_empty() {
        let chosen: Vec<&Value> = list(&proposals)
            .iter()
            .filter(|p| approved.contains(id_of(p)))
            .collect();
        let concepts = export::proposed_concepts(&chosen, &current_layer(&live.store)?)?;
        let candidate = tempfile::Builder::new()
            .prefix("news-librarian-candidate-")
            .tempdir()?;
        let keys = export::projection(&concepts, candidate.path())?;
        verify::report(
            ctx,
            &verify::verify_keys(candidate.path(), &keys, &ctx.root()?)?,
            &live.run.join("apply-verify.json"),
        )?;
    }
    if deciding(live)? != snapshot.taken {
        bail!("the run changed while it was being verified; nothing was applied");
    }
    let mut applied = commit_and_record(ctx, host, live, lock, &fixed);
    // The queue is secondary: failing to write it does not change what became of the
    // application.
    if let Err(problem) = snapshot.keep_queue(&live.run) {
        let committed = applied.as_ref().ok().and_then(|reply| reply["to"].as_str());
        let lead = committed.map_or_else(String::new, |revision| {
            format!("revision {revision} is committed and recorded, but ")
        });
        let warning = format!("{lead}{problem:#}");
        (ctx.say)(format_args!("WARN\t{warning}"));
        if let Ok(reply) = &mut applied {
            reply["queue_not_written"] = json!(warning);
        }
    }
    applied
}

/// The ids that the crate counts as approved by a person, without printing the states.
pub(super) fn approved_ids(host: &NewsSources, paths: &Paths) -> Result<BTreeSet<String>> {
    let file = librarian::load(&paths.proposals)?;
    let states =
        librarian::states(host, &|_| {}, &file, &open(&paths.run)?).map_err(|e| anyhow!(e))?;
    Ok(states
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["state"] == "approved-human")
        .filter_map(|row| row["id"].as_str().map(str::to_string))
        .collect())
}

pub(super) fn check(ctx: &Ctx<'_>, proposals: &Path) -> Result<Value> {
    let paths = ctx.paths(proposals)?;
    let host = news_sources(ctx, &paths.run)?;
    let (errors, warnings) = lint_step(ctx, &host, &paths)?;
    Ok(json!({ "errors": errors, "warnings": warnings }))
}

pub(super) fn gate(ctx: &Ctx<'_>, proposals: &Path) -> Result<Value> {
    let paths = ctx.paths(proposals)?;
    let host = news_sources(ctx, &paths.run)?;
    gate_step(ctx, &host, &paths)
}

pub(super) fn apply(ctx: &Ctx<'_>, proposals: &Path) -> Result<Value> {
    let store = ctx.store()?;
    // Held from before anything is read until the revision is written.
    let lock = lock_store(&store)?;
    let paths = Paths {
        run: ctx.run().to_path_buf(),
        store,
        proposals: proposals.to_path_buf(),
    };
    let decisions = paths.run.join("human.yaml");
    if !decisions.is_file() {
        bail!(
            "no decisions: {} must be owner-authored for apply, or generated by propose",
            decisions.display()
        );
    }
    let snapshot = Snapshot::take(&paths)?;
    let host = news_sources(ctx, snapshot.run())?;
    apply_step(ctx, &host, &paths, &lock, &snapshot)
}
