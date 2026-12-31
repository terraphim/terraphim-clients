//! The librarian: the parts of `terraphim-agent librarian` shared by the external-host actions
//! and the in-process `news` host.
//!
//! The gate, the decisions and the store are [`terraphim_librarian`]. A [`LibrarianHost`] holds
//! the source text and the checks that depend on it.

/// Unix only: publication relies on directory locks, symbolic links and process groups.
#[cfg(unix)]
pub mod news;

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use terraphim_librarian::proposal::NO_REVISION;
use terraphim_librarian::{Applied, Proposal, ProposalFile, Row, RunDir, Sources, Store, run};

/// Where the text lines for a person go. A machine-readable run drops them.
pub type Say<'a> = dyn Fn(std::fmt::Arguments<'_>) + 'a;

/// The source text and checks that a layer is built from.
pub trait LibrarianHost: Sources {
    /// The sha of the judge prompt that judges `p` now.
    fn prompt_sha(&self, p: &Proposal) -> Option<String>;
}

pub fn load(path: &Path) -> Result<ProposalFile> {
    let text = std::fs::read_to_string(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    ProposalFile::parse(&text).map_err(|e| anyhow!("{e}"))
}

pub fn open(path: &Path) -> Result<RunDir> {
    RunDir::open(path).map_err(|e| anyhow!(e))
}

/// Check every proposal and write `gate.json`, unless `before_write` objects.
pub fn gate<H: LibrarianHost>(
    host: &H,
    say: &Say<'_>,
    store: &Path,
    proposals: &Path,
    run: &Path,
    before_write: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    let file = load(proposals)?;
    let (head, layer) = Store::open(store).load_head()?;
    let head = head.as_deref().unwrap_or(NO_REVISION);
    if file.base_rev != head {
        bail!(
            "stale: the proposals were written against {}, HEAD is {head}",
            file.base_rev
        );
    }
    let report = terraphim_librarian::gate(&file, &layer, head, host);
    for p in &file.proposals {
        let r = &report.proposals[&p.id];
        let notes: Vec<&str> = r
            .reasons
            .iter()
            .chain(&r.human)
            .map(String::as_str)
            .collect();
        let word = if r.clean { "clean" } else { "REFUSED" };
        say(format_args!(
            "{word}\t{}\t{}\t{}",
            p.id,
            p.op_name(),
            notes.join(" | ")
        ));
    }
    let clean = report.proposals.values().filter(|r| r.clean).count();
    let combined = match report.combined.as_slice() {
        [] => "none".to_string(),
        lines => lines.join(" | "),
    };
    say(format_args!(
        "clean {clean} of {}; base alarms {}; alarms only in combination: {combined}",
        file.proposals.len(),
        report.base_alarms.len()
    ));
    before_write()?;
    open(run)?.write_gate(&report).map_err(|e| anyhow!(e))?;
    Ok(serde_json::to_value(&report)?)
}

/// The state of every proposal, reported, with the human queue written.
pub fn states<H: LibrarianHost>(
    host: &H,
    say: &Say<'_>,
    file: &ProposalFile,
    dir: &RunDir,
) -> Result<Value, String> {
    let gate = dir.gate()?;
    let rows = run::states_by(file, gate.as_ref(), &dir.verdicts()?, &dir.human()?, &|p| {
        host.prompt_sha(p)
    })?;
    for r in &rows {
        say(format_args!(
            "{}\t{}\t{}",
            r.state.as_str(),
            r.proposal.id,
            r.proposal.op_name()
        ));
    }
    let counts = run::counts(&rows);
    let counts: Vec<String> = counts.iter().map(|(k, v)| format!("{k}={v}")).collect();
    say(format_args!("states {}", counts.join("  ")));
    run::write_queue(dir, &rows)?;
    let row = |r: &Row| json!({ "id": r.proposal.id, "op": r.proposal.op_name(), "state": r.state.as_str() });
    Ok(rows.iter().map(row).collect())
}

/// Apply the approved proposals as one new revision.
///
/// On Unix the store is locked and an interrupted `news` publication is recovered first. Other
/// targets take no lock, and have no `news` host that could publish beside them.
pub fn apply<H: LibrarianHost>(
    host: &H,
    say: &Say<'_>,
    store: &Path,
    proposals: &Path,
    run: &Path,
) -> Result<Value> {
    #[cfg(unix)]
    let _lock = news::publish::lock_store(store)?;
    commit_approved(host, say, store, proposals, run)
}

/// [`apply`] for a caller that already holds the store's lock.
#[cfg(unix)]
pub(crate) fn apply_locked<H: LibrarianHost>(
    host: &H,
    say: &Say<'_>,
    lock: &news::publish::StoreLock,
    proposals: &Path,
    run: &Path,
) -> Result<Value> {
    commit_approved(host, say, lock.store(), proposals, run)
}

fn commit_approved<H: LibrarianHost>(
    host: &H,
    say: &Say<'_>,
    store: &Path,
    proposals: &Path,
    run: &Path,
) -> Result<Value> {
    let file = load(proposals)?;
    let dir = open(run)?;
    let states = states(host, say, &file, &dir).map_err(|e| anyhow!(e))?;
    let at = jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let prompt = |p: &Proposal| host.prompt_sha(p);
    match run::apply_by(&Store::open(store), &file, &dir, &prompt, host, &at) {
        Ok(Applied::Nothing) => {
            say(format_args!("nothing approved; the layer is unchanged"));
            Ok(json!({ "states": states, "applied": [], "from": null, "to": null }))
        }
        Ok(Applied::Committed { from, to, ids }) => {
            say(format_args!(
                "applied {}: revision {} -> {to}",
                ids.len(),
                from.as_deref().unwrap_or(NO_REVISION)
            ));
            Ok(json!({ "states": states, "applied": ids, "from": from, "to": to }))
        }
        Err(e) => bail!(e),
    }
}
