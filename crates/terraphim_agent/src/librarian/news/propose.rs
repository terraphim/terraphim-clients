//! `propose`: build a gated, verified vocabulary pull request from a run.
//!
//! Everything is built in staging folders while the store is locked, then published as one
//! journalled transaction (see [`super::publish`]). A revision is removed only when this run's
//! own apply record shows that this run created it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terraphim_librarian::decide::HumanDecision;
use terraphim_librarian::proposal::NO_REVISION;
use terraphim_librarian::{Layer, Store};

use super::flow::{Paths, Snapshot, apply_step, approved_ids, gate_step, news_sources};
use super::lint::{id_of, list, load_proposals};
use super::publish::{
    Obsolete, Plan, copy_tree, disjoint, exists, is_reachable, is_revision, lock_store,
    mirror_tree, publish, resolve,
};
use super::sources::{current_layer, head, restore_empty_folders};
use super::text::{quoted, read_json, read_text, validate_date, write_atomic, write_json};
use super::{Ctx, DEFAULT_STORE, export, render, verify};

pub(super) const PR_DECISIONS: &str = "pr-decisions.json";
const PR_STATE: &str = "pr-state.json";
const GENERATED_HEADER: &str = "# generated crate adapter for a vocabulary proposal PR.";
const OVERWRITES: &str = "# propose overwrites this file";
const CARRIED: &str = "carried over from an earlier run: ";

pub(super) struct Request<'a> {
    pub proposals: &'a Path,
    pub out: Option<&'a Path>,
    pub by: &'a str,
    pub date: Option<&'a str>,
}

/// `pr-state.json`: what this run last proposed.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    base_rev: String,
    #[serde(default)]
    base_run_applied_log: String,
    applied_rev: String,
    /// The revision before `applied_rev`; `HEAD` still names it if a publish was interrupted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior_applied_rev: Option<String>,
    /// Every proposal id that has had a decision entry, so that a new one is not read as deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proposal_ids: Option<BTreeSet<String>>,
    /// The hash of the generated `human.yaml`, so that an edit of it is not silently undone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adapter_sha256: Option<String>,
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    exists(path)?.then(|| read_text(path)).transpose()
}

fn check_revision_id(rev: &str) -> Result<()> {
    if rev != NO_REVISION && !is_revision(rev) {
        bail!("{} is not a revision id", quoted(rev));
    }
    Ok(())
}

fn load_state(run: &Path, store: &Path, base_rev: &str) -> Result<State> {
    let path = run.join(PR_STATE);
    let current = head(store)?;
    if exists(&path)? {
        let state: State = serde_json::from_value(read_json(&path)?)
            .with_context(|| path.display().to_string())?;
        for rev in [&state.base_rev, &state.applied_rev]
            .into_iter()
            .chain(&state.prior_applied_rev)
        {
            check_revision_id(rev)?;
        }
        if state.base_rev != base_rev {
            bail!("pr-state.json belongs to a different base_rev");
        }
        if current != state.applied_rev && state.prior_applied_rev.as_ref() != Some(&current) {
            bail!(
                "cannot rebuild: store HEAD is {current}, expected this run's {}",
                state.applied_rev
            );
        }
        return Ok(state);
    }
    if current != base_rev {
        bail!("cannot propose from {base_rev}: store HEAD is {current}");
    }
    Ok(State {
        base_rev: base_rev.to_string(),
        base_run_applied_log: read_optional(&run.join("applied.jsonl"))?.unwrap_or_default(),
        applied_rev: base_rev.to_string(),
        prior_applied_rev: None,
        proposal_ids: None,
        adapter_sha256: None,
    })
}

fn git(folder: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The main branch that already holds revision `rev` of the store at `store`, if any.
fn merged_into(store: &Path, rev: &str) -> Option<&'static str> {
    let existing = store.ancestors().find(|a| a.is_dir())?;
    let top = PathBuf::from(git(existing, &["rev-parse", "--show-toplevel"])?);
    let real = existing
        .canonicalize()
        .ok()?
        .join(store.strip_prefix(existing).ok()?);
    let relative = real.strip_prefix(top.canonicalize().ok()?).ok()?;
    let parent = relative.join("revs").join(rev).join("PARENT");
    let parent = parent.to_str()?;
    [
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ]
    .into_iter()
    .find(|branch| git(&top, &["cat-file", "-e", &format!("{branch}:{parent}")]).is_some())
}

/// A merged run is final: rebuilding it would remove a revision that main holds.
fn refuse_merged(ctx: &Ctx<'_>, store: &Path, state: &State) -> Result<()> {
    if state.applied_rev == state.base_rev {
        return Ok(());
    }
    let live = ctx.root().ok().map(|r| r.join(DEFAULT_STORE));
    let merged = std::iter::once(store.to_path_buf())
        .chain(live)
        .find_map(|s| merged_into(&s, &state.applied_rev));
    match merged {
        Some(branch) => bail!(
            "this run is merged: {branch} holds revision {}; start a fresh run folder",
            state.applied_rev
        ),
        None => Ok(()),
    }
}

/// The revisions from `base_rev` back to the first, copied into `destination`.
fn base_store(source: &Path, destination: &Path, base_rev: &str) -> Result<BTreeSet<String>> {
    std::fs::create_dir_all(destination)?;
    let mut chain = BTreeSet::new();
    let mut rev = base_rev.to_string();
    let candidate = Store::open(destination);
    while rev != NO_REVISION {
        let invalid = || anyhow!("cannot rebuild: base ancestor {rev} is missing or invalid");
        let folder = source.join("revs").join(&rev);
        if !folder.join("PARENT").is_file() || !chain.insert(rev.clone()) {
            return Err(invalid());
        }
        copy_tree(&folder, &destination.join("revs").join(&rev))?;
        restore_empty_folders(destination)?;
        candidate.load(&rev).with_context(invalid)?;
        rev = candidate
            .parent(&rev)?
            .unwrap_or_else(|| NO_REVISION.to_string());
    }
    if base_rev != NO_REVISION {
        write_atomic(
            &destination.join("HEAD"),
            format!("{base_rev}\n").as_bytes(),
        )?;
    }
    Ok(chain)
}

fn revisions(store: &Path) -> Result<BTreeSet<String>> {
    let folder = store.join("revs");
    if !exists(&folder)? {
        return Ok(BTreeSet::new());
    }
    let entries = std::fs::read_dir(&folder).with_context(|| folder.display().to_string())?;
    let mut out = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        if entry.path().is_dir() {
            out.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(out)
}

fn record_sha<'a>(gate: &'a Value, id: &str) -> Option<&'a str> {
    gate["proposals"][id]["sha"].as_str()
}

/// Warnings of earlier runs that still describe a proposal in the file, marked as carried over.
fn merge_warnings(
    current: &[String],
    prior: &[String],
    proposals: &Value,
    prior_gate: &Value,
    gate: &Value,
) -> Vec<String> {
    let mut out = current.to_vec();
    for warning in prior {
        let text = warning.strip_prefix(CARRIED).unwrap_or(warning);
        let Some((id, _)) = text.split_once(": ") else {
            continue;
        };
        let proposed = list(proposals).iter().any(|p| id_of(p) == id);
        let changed = record_sha(prior_gate, id).is_some_and(|s| record_sha(gate, id) != Some(s));
        let labelled = format!("{CARRIED}{text}");
        if proposed && !changed && !out.iter().any(|w| w == text || *w == labelled) {
            out.push(labelled);
        }
    }
    out
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// Read, or on the first run write, the editable decisions. A proposal that has never had an
/// entry (`known` lists those that have) gets the default one.
fn decision_file(
    path: &Path,
    proposals: &Value,
    gate: &Value,
    by: &str,
    known: Option<&BTreeSet<String>>,
) -> Result<Value> {
    let provenance = json!({"approval": "merge of the vocabulary proposal PR", "proposed_by": by,
                            "base_rev": proposals["base_rev"]});
    let default = |id: &str| -> Result<Value> {
        let record = &gate["proposals"][id];
        let sha = record["sha"]
            .as_str()
            .ok_or_else(|| anyhow!("gate.json has no record of {id}"))?;
        let decision = if record["clean"] == true {
            "approve"
        } else {
            "reject"
        };
        Ok(json!({"id": id, "sha": sha, "decision": decision}))
    };
    if !path.is_file() {
        let decisions: Vec<Value> = list(proposals)
            .iter()
            .map(|p| default(id_of(p)))
            .collect::<Result<_>>()?;
        let value = json!({"provenance": provenance, "decisions": decisions});
        write_json(path, &value)?;
        return Ok(value);
    }
    let shown = path.display();
    let mut value = read_json(path)?;
    let Some(decisions) = value["decisions"].as_array() else {
        bail!("{shown}: decisions must be a list");
    };
    let mut decisions = decisions.clone();
    let mut seen = BTreeSet::new();
    for d in &decisions {
        let exact = d
            .as_object()
            .filter(|m| m.len() == 3)
            .and_then(|m| Some((m.get("id")?.as_str()?, m.get("sha")?, m.get("decision")?)));
        let Some((id, sha, decision)) = exact else {
            bail!("{shown}: each decision needs exactly id, sha and decision");
        };
        let Some(current) = record_sha(gate, id).filter(|_| seen.insert(id.to_string())) else {
            bail!("{shown}: duplicate or unknown decision id {}", quoted(id));
        };
        if sha != current {
            bail!("{shown}: stale sha for {id}; review the changed proposal");
        }
        if decision != "approve" && decision != "reject" {
            bail!("{shown}: {id} decision must be approve or reject");
        }
    }
    if let Some(known) = known {
        for p in list(proposals) {
            let id = id_of(p);
            if !known.contains(id) && !seen.contains(id) {
                decisions.push(default(id)?);
            }
        }
    }
    value["decisions"] = Value::from(decisions);
    value["provenance"] = provenance;
    write_json(path, &value)?;
    Ok(value)
}

type Effective = BTreeMap<String, &'static str>;

fn effective_decisions(
    proposals: &Value,
    gate: &Value,
    decisions: &Value,
) -> (Effective, BTreeMap<String, String>) {
    let requested: BTreeMap<&str, &str> = decisions["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| Some((d["id"].as_str()?, d["decision"].as_str()?)))
        .collect();
    let (mut effective, mut notes) = (Effective::new(), BTreeMap::new());
    for p in list(proposals) {
        let id = id_of(p);
        let note = if gate["proposals"][id]["clean"] != true {
            Some("gate refused proposal")
        } else if requested.get(id) != Some(&"approve") {
            Some(if requested.contains_key(id) {
                "explicit reject"
            } else {
                "decision entry deleted"
            })
        } else {
            None
        };
        let decision = if note.is_some() { "reject" } else { "approve" };
        effective.insert(id.to_string(), decision);
        if let Some(note) = note {
            notes.insert(id.to_string(), note.to_string());
        }
    }
    loop {
        let dependant = list(proposals).iter().find_map(|p| {
            let id = id_of(p);
            (effective.get(id) == Some(&"approve"))
                .then(|| {
                    strings(&p["needs"])
                        .into_iter()
                        .find(|need| effective.get(need) != Some(&"approve"))
                })
                .flatten()
                .map(|need| (id.to_string(), need))
        });
        let Some((id, need)) = dependant else {
            return (effective, notes);
        };
        notes.insert(id.clone(), format!("dependency {need} rejected"));
        effective.insert(id, "reject");
    }
}

/// A double-quoted string that YAML reads back exactly, in ASCII only.
fn yaml_quoted(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            ' '..='~' => out.push(c),
            c if (c as u32) <= 0xffff => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push('"');
    out
}

/// The text bare when YAML reads it as that same string, else quoted.
fn yaml_scalar(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && matches!(terraphim_yaml::from_str::<Value>(text), Ok(Value::String(s)) if s == text);
    if plain {
        text.to_string()
    } else {
        yaml_quoted(text)
    }
}

/// The `human.yaml` that the crate reads, marked as generated.
fn adapter(
    proposals: &Value,
    gate: &Value,
    effective: &Effective,
    by: &str,
    date: &str,
) -> Result<String> {
    let mut lines = vec![
        GENERATED_HEADER.to_string(),
        "# These are proposed branch decisions, not a claim that the owner approved before review."
            .to_string(),
        format!(
            "# Approval mechanism: merge of this PR; proposer/mechanism: {}.",
            yaml_quoted(by)
        ),
        format!("{OVERWRITES}: to change a decision, edit pr-decisions.json and rerun."),
    ];
    for p in list(proposals) {
        let id = id_of(p);
        let (Some(sha), Some(decision)) = (record_sha(gate, id), effective.get(id)) else {
            bail!("gate.json has no record of {id}");
        };
        lines.push(format!(
            "- {{id: {}, sha: {}, decision: {decision}, by: {}, date: {}}}",
            yaml_scalar(id),
            yaml_scalar(sha),
            yaml_quoted(by),
            yaml_quoted(date)
        ));
    }
    let text = lines.join("\n") + "\n";
    let back: Option<Vec<HumanDecision>> =
        terraphim_yaml::from_str(&text).context("the generated human.yaml does not read back")?;
    let back = back.unwrap_or_default();
    let ids: Vec<&str> = list(proposals).iter().map(id_of).collect();
    if back.iter().map(|d| d.id.as_str()).ne(ids) {
        bail!("the generated human.yaml does not read back");
    }
    Ok(text)
}

/// One line of `applied.jsonl`.
#[derive(Debug, Deserialize)]
struct ApplyRecord {
    at: String,
    from: String,
    to: String,
    applied: Vec<Value>,
}

fn records(log: &str) -> impl Iterator<Item = (&str, ApplyRecord)> {
    log.lines()
        .filter_map(|line| Some((line, serde_json::from_str(line).ok()?)))
}

fn logged(log: &str, from: &str, to: &str) -> bool {
    records(log).any(|(_, r)| r.from == from && r.to == to)
}

/// Whether the records in the run folder `run` show that it created `revision` on `parent`: its
/// `pr-state.json` names it as proposed from that base, and its apply log records the step.
pub(super) fn created_by_run(run: &Path, parent: &str, revision: &str) -> Result<bool> {
    let path = run.join(PR_STATE);
    if !exists(&path)? {
        return Ok(false);
    }
    let state: State =
        serde_json::from_value(read_json(&path)?).with_context(|| path.display().to_string())?;
    let log = read_optional(&run.join("applied.jsonl"))?.unwrap_or_default();
    Ok(state.base_rev == parent
        && (state.applied_rev == revision || state.prior_applied_rev.as_deref() == Some(revision))
        && logged(&log, parent, revision))
}

/// Give a repeated apply the line it had before, so that a rerun that changes nothing writes the
/// same bytes. `base` is the part of the log that predates this run's proposals.
fn keep_apply_record(base: &str, live: &str, staged: &str) -> String {
    let kept: Vec<&str> = staged
        .lines()
        .enumerate()
        .map(|(i, line)| {
            if i < base.lines().count() {
                return line;
            }
            let Ok(new) = serde_json::from_str::<ApplyRecord>(line) else {
                return line;
            };
            records(live)
                .find(|(_, old)| {
                    (&old.from, &old.to, &old.applied) == (&new.from, &new.to, &new.applied)
                        && old.at != new.at
                })
                .map_or(line, |(old, _)| old)
        })
        .collect();
    kept.iter().map(|line| format!("{line}\n")).collect()
}

/// The revisions that publishing `new_rev` replaces. Each must be shown to be this run's own:
/// intact, a child of the base, and recorded in this run's apply log. Nothing has been changed
/// when this refuses.
fn obsolete_revisions(
    store: &Path,
    chain: &BTreeSet<String>,
    state: &State,
    live_log: &str,
    new_rev: &str,
) -> Result<Vec<Obsolete>> {
    let recorded: BTreeSet<&str> = std::iter::once(state.applied_rev.as_str())
        .chain(state.prior_applied_rev.as_deref())
        .filter(|r| *r != NO_REVISION && *r != new_rev && !chain.contains(*r))
        .collect();
    let extras: Vec<String> = revisions(store)?
        .into_iter()
        .filter(|r| !chain.contains(r) && !recorded.contains(r.as_str()) && r != new_rev)
        .collect();
    if !extras.is_empty() {
        bail!(
            "cannot rebuild while the store has unrelated fork revisions: {}",
            extras.join(", ")
        );
    }
    restore_empty_folders(store)?;
    let candidate = Store::open(store);
    let mut obsolete = Vec::new();
    for old in recorded {
        if !exists(&store.join("revs").join(old))? {
            continue;
        }
        let logged = logged(live_log, &state.base_rev, old);
        let child = candidate.load(old).is_ok()
            && candidate.parent(old)?.as_deref().unwrap_or(NO_REVISION) == state.base_rev;
        if !(logged && child) {
            bail!(
                "cannot show that this run created revision {old} (it needs an intact child of {} recorded in applied.jsonl); nothing was changed, reconcile it by hand",
                state.base_rev
            );
        }
        obsolete.push(Obsolete {
            revision: old.to_string(),
            parent: state.base_rev.clone(),
        });
    }
    Ok(obsolete)
}

/// The proposer that the run's other records name: `pr-decisions.json` and `pr-body.md` must
/// both name one, and the same one.
fn recorded_proposer(run: &Path) -> Result<Option<String>> {
    let named = |value: Value| value.as_str().map(str::to_string);
    let decisions = run.join(PR_DECISIONS);
    if !exists(&decisions)? {
        return Ok(None);
    }
    let decided = named(read_json(&decisions)?["provenance"]["proposed_by"].take());
    let body = read_optional(&run.join("pr-body.md"))?.unwrap_or_default();
    let described = body
        .lines()
        .find(|l| l.starts_with("{\"proposed_by\""))
        .and_then(|l| serde_json::from_str::<Value>(l).ok())
        .and_then(|mut v| named(v["proposed_by"].take()));
    Ok(decided.filter(|by| described.as_ref() == Some(by)))
}

/// A run that predates `adapter_sha256` keeps no record of the adapter's bytes. It is untouched
/// only if every part of it follows from the run's other records: the proposer from
/// [`recorded_proposer`], the date and decisions from the recorded apply, the order from the
/// proposals and the hashes from `gate.json`. The adapter itself is never the source of any of
/// them. A date that no apply recorded cannot be shown, so such a run is refused. The decisions
/// in `pr-decisions.json` are not used: editing them is the way to change a decision.
fn legacy_adapter_is_untouched(
    run: &Path,
    state: &State,
    proposals: &Value,
    text: &str,
) -> Result<bool> {
    let gate_path = run.join("gate.json");
    if state.applied_rev == state.base_rev || !exists(&gate_path)? {
        return Ok(false);
    }
    let log = read_optional(&run.join("applied.jsonl"))?.unwrap_or_default();
    let record = records(&log)
        .filter(|(_, r)| r.from == state.base_rev && r.to == state.applied_rev)
        .last();
    let (Some((_, record)), Some(by)) = (record, recorded_proposer(run)?) else {
        return Ok(false);
    };
    let Some(date) = record.at.get(..10) else {
        return Ok(false);
    };
    let gate = read_json(&gate_path)?;
    let gated: Vec<Value> = list(proposals)
        .iter()
        .filter(|p| record_sha(&gate, id_of(p)).is_some())
        .cloned()
        .collect();
    if gate["proposals"].as_object().map(serde_json::Map::len) != Some(gated.len()) {
        return Ok(false);
    }
    let approved: BTreeSet<&str> = record
        .applied
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    let effective: Effective = gated
        .iter()
        .map(|p| {
            let id = id_of(p);
            let decision = if approved.contains(id) {
                "approve"
            } else {
                "reject"
            };
            (id.to_string(), decision)
        })
        .collect();
    let expected: String = adapter(&json!({ "proposals": gated }), &gate, &effective, &by, date)?
        .lines()
        // The one line that the Python tool did not write.
        .filter(|line| !line.starts_with(OVERWRITES))
        .map(|line| format!("{line}\n"))
        .collect();
    Ok(expected == text)
}

pub(super) fn propose(ctx: &Ctx<'_>, request: &Request<'_>) -> Result<Value> {
    let run = resolve(ctx.run())?;
    let store = resolve(&ctx.store()?)?;
    let out = resolve(&ctx.kg_out(&request.out.map(Path::to_path_buf))?)?;
    let by = request.by;
    if !(by.starts_with("pr-review:") || by.starts_with("pr-merge:")) {
        bail!("--by must start with pr-review: or pr-merge:");
    }
    let today = chrono::Utc::now().date_naive().to_string();
    let date = request.date.filter(|d| !d.is_empty()).unwrap_or(&today);
    validate_date(date)?;
    disjoint(&[("--run", &run), ("--store", &store), ("--out", &out)])?;
    let _lock = lock_store(&store)?;
    let live_adapter = read_optional(&run.join("human.yaml"))?;
    if live_adapter
        .as_ref()
        .is_some_and(|t| !t.starts_with(GENERATED_HEADER))
    {
        bail!(
            "refusing to replace owner-authored human.yaml: {}",
            run.join("human.yaml").display()
        );
    }
    let proposals = load_proposals(request.proposals)?;
    let base_rev = proposals["base_rev"].as_str().unwrap_or(NO_REVISION);
    check_revision_id(base_rev)?;
    let seen_head = head(&store)?;
    let state = load_state(&run, &store, base_rev)?;
    if let Some(text) = &live_adapter {
        let untouched = match &state.adapter_sha256 {
            Some(expected) => sha256(text) == *expected,
            None => legacy_adapter_is_untouched(&run, &state, &proposals, text)?,
        };
        if !untouched {
            bail!(
                "{} was edited after propose wrote it, or cannot be shown not to have been; change pr-decisions.json instead, or delete human.yaml to regenerate it",
                run.join("human.yaml").display()
            );
        }
    }
    let live_log = read_optional(&run.join("applied.jsonl"))?.unwrap_or_default();
    refuse_merged(ctx, &store, &state)?;

    let parent = run
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", run.display()))?;
    let workspace = tempfile::Builder::new()
        .prefix("news-librarian-propose-")
        .tempdir_in(parent)?;
    let staged_run = workspace.path().join("run");
    let staged_out = workspace.path().join("out");
    let candidate = workspace.path().join("store");
    copy_tree(&run, &staged_run)?;
    if is_reachable(&out)? {
        mirror_tree(&out, &staged_out)?;
    } else {
        std::fs::create_dir_all(&staged_out)?;
    }
    let optional_json = |name: &str| -> Result<Value> {
        let path = staged_run.join(name);
        if path.is_file() {
            read_json(&path)
        } else {
            Ok(Value::Null)
        }
    };
    let prior_warnings = strings(&optional_json("lint.json")?["warnings"]);
    let prior_gate = optional_json("gate.json")?;
    let chain = base_store(&store, &candidate, base_rev)?;
    let file = resolve(request.proposals)?;
    let paths = Paths {
        run: staged_run.clone(),
        store: candidate.clone(),
        proposals: file
            .strip_prefix(&run)
            .map_or_else(|_| file.clone(), |inside| staged_run.join(inside)),
    };
    let adapter_path = staged_run.join("human.yaml");
    if adapter_path.is_file() {
        std::fs::remove_file(&adapter_path)?;
    }
    let host = news_sources(ctx, &staged_run)?;
    gate_step(ctx, &host, &paths)?;
    let gate = read_json(&staged_run.join("gate.json"))?;
    let mut lint = read_json(&staged_run.join("lint.json"))?;
    lint["warnings"] = json!(merge_warnings(
        &strings(&lint["warnings"]),
        &prior_warnings,
        &proposals,
        &prior_gate,
        &gate,
    ));
    write_json(&staged_run.join("lint.json"), &lint)?;

    let decisions = decision_file(
        &staged_run.join(PR_DECISIONS),
        &proposals,
        &gate,
        by,
        state.proposal_ids.as_ref(),
    )?;
    let (effective, notes) = effective_decisions(&proposals, &gate, &decisions);
    let adapter_text = adapter(&proposals, &gate, &effective, by, date)?;
    write_atomic(&adapter_path, adapter_text.as_bytes())?;
    let crate_approved = approved_ids(&host, &paths)?;
    let expected: BTreeSet<String> = effective
        .iter()
        .filter(|(_, decision)| **decision == "approve")
        .map(|(id, _)| id.clone())
        .collect();
    if crate_approved != expected {
        bail!(
            "crate approved-human ids do not match effective PR approvals: crate={crate_approved:?}, effective={expected:?}"
        );
    }
    write_json(&staged_run.join("apply-verify.json"), &json!([]))?;
    let applied_log = staged_run.join("applied.jsonl");
    if !state.base_run_applied_log.is_empty() {
        write_atomic(&applied_log, state.base_run_applied_log.as_bytes())?;
    } else if applied_log.is_file() {
        std::fs::remove_file(&applied_log)?;
    }
    let candidate_lock = lock_store(&candidate)?;
    apply_step(
        ctx,
        &host,
        &paths,
        &candidate_lock,
        &Snapshot::take(&paths)?,
    )?;
    if let Some(staged_log) = read_optional(&applied_log)? {
        let kept = keep_apply_record(&state.base_run_applied_log, &live_log, &staged_log);
        write_atomic(&applied_log, kept.as_bytes())?;
    }

    let new_rev = head(&candidate)?;
    let layer = if new_rev == NO_REVISION {
        Layer::default()
    } else {
        current_layer(&candidate)?
    };
    let concepts = export::layer_entries(&layer);
    {
        let exported = tempfile::Builder::new()
            .prefix("news-librarian-pr-export-")
            .tempdir()?;
        let keys = export::projection(&concepts, exported.path())?;
        let rows = verify::verify_keys(exported.path(), &keys, &ctx.root()?)?;
        verify::report(ctx, &rows, &staged_run.join("verify.json"))?;
    }
    export::projection(&concepts, &staged_out)?;

    let mut proposal_ids = state.proposal_ids.clone().unwrap_or_default();
    proposal_ids.extend(list(&proposals).iter().map(|p| id_of(p).to_string()));
    let next = State {
        applied_rev: new_rev.clone(),
        prior_applied_rev: if new_rev == state.applied_rev {
            state.prior_applied_rev.clone()
        } else {
            Some(state.applied_rev.clone())
        },
        proposal_ids: Some(proposal_ids),
        adapter_sha256: Some(sha256(&adapter_text)),
        ..state.clone()
    };
    write_json(&staged_run.join(PR_STATE), &next)?;
    render::review_page(
        &staged_run,
        &proposals,
        Some(
            "This branch is a PR proposal. Merging it is approval; `human.yaml` is a generated crate adapter, not a pre-merge owner decision.",
        ),
    )?;
    render::pr_body(
        &staged_run,
        &render::Outcome {
            proposals: &proposals,
            gate: &gate,
            effective: &effective,
            notes: &notes,
            by,
            revision: &new_rev,
        },
    )?;
    let current = head(&store)?;
    if current != seen_head {
        bail!(
            "store HEAD moved from {seen_head} to {current} while this proposal was built; nothing was changed"
        );
    }
    let obsolete = obsolete_revisions(&store, &chain, &state, &live_log, &new_rev)?;
    // A revision that is already there is kept only if it is intact.
    let revision = if new_rev == state.base_rev {
        None
    } else if exists(&store.join("revs").join(&new_rev))? {
        restore_empty_folders(&store)?;
        Store::open(&store).load(&new_rev).with_context(|| {
            format!("revision {new_rev} already exists and does not match its files")
        })?;
        None
    } else {
        Some((new_rev.clone(), candidate.join("revs").join(&new_rev)))
    };
    let pending = publish(&Plan {
        store: store.clone(),
        folders: vec![(staged_out, out), (staged_run, run.clone())],
        run: Some(run),
        revision,
        head: Some((seen_head, new_rev.clone())),
        obsolete,
    })?;

    let approved = expected.len();
    let rejected = effective.len() - approved;
    let suffix = if new_rev == state.base_rev {
        "; no store revision applied".to_string()
    } else {
        format!("; store revision {new_rev}")
    };
    (ctx.say)(format_args!(
        "PR proposal: approved {approved}, rejected {rejected}{suffix}"
    ));
    let reply = json!({"approved": approved, "rejected": rejected, "revision": new_rev});
    Ok(ctx.with_pending(reply, "published", &pending))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposals() -> Value {
        json!({"base_rev": "none", "proposals": [
            {"id": "C1", "op": "add_class"},
            {"id": "T1", "op": "add_term", "needs": ["C1"]},
        ]})
    }

    fn gate(sha_t1: &str) -> Value {
        json!({"proposals": {"C1": {"sha": "aa", "clean": true},
                             "T1": {"sha": sha_t1, "clean": true}}})
    }

    #[test]
    fn a_proposal_without_an_entry_is_new_unless_it_had_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PR_DECISIONS);
        let decided = json!({"decisions": [{"id": "C1", "sha": "aa", "decision": "approve"}]});
        let ids = |known: &[&str]| known.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        for (known, expected) in [(ids(&["C1"]), "approve"), (ids(&["C1", "T1"]), "reject")] {
            write_json(&path, &decided).unwrap();
            let value = decision_file(
                &path,
                &proposals(),
                &gate("bb"),
                "pr-review:x",
                Some(&known),
            )
            .unwrap();
            let (effective, notes) = effective_decisions(&proposals(), &gate("bb"), &value);
            assert_eq!(effective["T1"], expected);
            assert_eq!(notes.contains_key("T1"), expected == "reject");
        }
    }

    #[test]
    fn warnings_of_removed_or_changed_proposals_expire() {
        let prior = [
            "T1: old wording".to_string(),
            format!("{CARRIED}C1: older"),
            "T9: gone".to_string(),
            "no proposal named".to_string(),
        ];
        let same = merge_warnings(&[], &prior, &proposals(), &gate("bb"), &gate("bb"));
        assert_eq!(
            same,
            [
                format!("{CARRIED}T1: old wording"),
                format!("{CARRIED}C1: older")
            ]
        );
        let changed = merge_warnings(&[], &prior, &proposals(), &gate("bb"), &gate("cc"));
        assert_eq!(changed, [format!("{CARRIED}C1: older")]);
        let fresh = ["C1: older".to_string()];
        let again = merge_warnings(
            &fresh,
            &prior[1..2],
            &proposals(),
            &Value::Null,
            &gate("bb"),
        );
        assert_eq!(again, fresh);
    }

    #[test]
    fn the_adapter_reads_back_hostile_provenance() {
        let by = "pr-review:x\"}\n- {id: T9}\u{2028}\u{85}\\ é 🦀";
        let effective: Effective =
            [("C1".to_string(), "approve"), ("T1".to_string(), "reject")].into();
        let text = adapter(&proposals(), &gate("1e5"), &effective, by, "2099-01-02").unwrap();
        assert!(text.is_ascii(), "{text}");
        let back: Vec<HumanDecision> = terraphim_yaml::from_str(&text).unwrap();
        assert_eq!(back.len(), 2);
        assert!(back.iter().all(|d| d.by.as_deref() == Some(by)), "{back:?}");
        assert_eq!(back[1].sha, "1e5");
    }

    fn line(at: &str, to: &str) -> String {
        format!(r#"{{"at":"{at}","from":"none","to":"{to}","applied":[{{"id":"C1"}}]}}"#)
    }

    #[test]
    fn a_repeated_apply_keeps_its_first_record() {
        let (first, later) = ("2001-01-01T00:00:00Z", "2002-02-02T00:00:00Z");
        let live = line(first, "a") + "\n";
        assert_eq!(keep_apply_record("", &live, &line(later, "a")), live);
        let other = line(later, "b") + "\n";
        assert_eq!(keep_apply_record("", &live, &other), other);
    }

    #[test]
    fn only_a_recorded_child_of_the_base_is_obsolete() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path());
        let sibling = |class: &str| {
            let mut layer = Layer::default();
            layer.data.classes.insert(class.into(), "c".into());
            let rev = store.commit(None, &layer).unwrap();
            std::fs::remove_file(dir.path().join("HEAD")).unwrap();
            rev
        };
        let (one, two) = (sibling("one"), sibling("two"));
        let state = |applied: &str, prior: &str| State {
            base_rev: NO_REVISION.into(),
            base_run_applied_log: String::new(),
            applied_rev: applied.into(),
            prior_applied_rev: Some(prior.into()),
            proposal_ids: None,
            adapter_sha256: None,
        };
        let log = line("2001-01-01T00:00:00Z", &one);
        let none = BTreeSet::new();
        // The state names a revision that this run's log does not.
        for wrong in [state(&two, &one), state(&one, &two)] {
            let error = obsolete_revisions(dir.path(), &none, &wrong, &log, NO_REVISION)
                .unwrap_err()
                .to_string();
            assert!(error.contains("cannot show"), "{error}");
        }
        assert!(store.load(&one).is_ok() && store.load(&two).is_ok());
        std::fs::remove_dir_all(dir.path().join("revs").join(&two)).unwrap();
        let right = state(&one, &two);
        assert_eq!(
            obsolete_revisions(dir.path(), &none, &right, &log, NO_REVISION).unwrap(),
            [Obsolete {
                revision: one.clone(),
                parent: NO_REVISION.into()
            }]
        );
        // Recorded but altered on disk is not intact.
        std::fs::write(dir.path().join("revs").join(&one).join("layer.yaml"), "x").unwrap();
        assert!(obsolete_revisions(dir.path(), &none, &right, &log, NO_REVISION).is_err());
    }
}
