//! The pages a person reads: `review.md` and `pr-body.md`. Proposer and feed text is always
//! fenced.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};

use super::collect::load_units;
use super::lint::{id_of, list};
use super::propose::PR_DECISIONS;
use super::text::{read_json, safe_json, write_atomic};

/// Untrusted or proposer text for a page: inert inside a fence that it cannot close, because
/// every line is one JSON value and so never starts with a fence.
fn block(values: &[Value]) -> Result<Vec<String>> {
    let mut lines = vec!["~~~json".to_string()];
    if values.is_empty() {
        lines.push(safe_json(&"none")?);
    }
    for value in values {
        lines.push(safe_json(value)?);
    }
    lines.push("~~~".to_string());
    Ok(lines)
}

fn items(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

/// A proposal without its id.
fn body(proposal: &Value) -> Value {
    let mut shown = proposal.clone();
    if let Some(map) = shown.as_object_mut() {
        map.remove("id");
    }
    shown
}

fn record<'a>(gate: &'a Value, id: &str) -> Result<&'a Value> {
    gate["proposals"]
        .get(id)
        .ok_or_else(|| anyhow!("gate.json has no record of {id}"))
}

/// Every proposal with the hash a decision must name. The crate's own queue leaves out those
/// that wait for a judge; no judge is configured here, so the owner decides those too.
///
/// Headings hold only an id and an op that `lint` has restricted; everything else is fenced.
fn decision_lines(run: &Path, proposals: &Value) -> Result<Vec<String>> {
    let path = run.join("gate.json");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let gate = read_json(&path)?;
    let mut lines = vec![
        String::new(),
        "## Decisions needed".to_string(),
        String::new(),
        "Add one line per decision to `human.yaml`: `- {id: T1, sha: <sha>, decision: approve, by: <name>, date: <YYYY-MM-DD>}`.".to_string(),
    ];
    for p in list(proposals) {
        let id = id_of(p);
        let r = record(&gate, id)?;
        let state = if r["clean"] == true {
            "clean"
        } else {
            "REFUSED by the gate"
        };
        lines.extend([
            String::new(),
            format!("### {id} {}: {state}", p["op"].as_str().unwrap_or("?")),
            String::new(),
            format!("sha: `{}`", r["sha"].as_str().unwrap_or("?")),
            String::new(),
        ]);
        let mut shown = vec![body(p)];
        shown.extend(
            items(&r["reasons"])
                .into_iter()
                .map(|x| json!({ "refused": x })),
        );
        shown.extend(items(&r["human"]).into_iter().map(|x| json!({ "flag": x })));
        lines.extend(block(&shown)?);
    }
    Ok(lines)
}

/// Lead each note with the units that the reviewed edit must cite.
fn with_units(notes: &Value) -> Vec<Value> {
    items(notes)
        .into_iter()
        .map(|mut note| {
            let mut units: Vec<Value> = Vec::new();
            for e in items(&note["evidence"]) {
                if !units.contains(&e["unit"]) {
                    units.push(e["unit"].clone());
                }
            }
            note["units"] = Value::from(units);
            note
        })
        .collect()
}

pub(super) fn review_page(run: &Path, proposals: &Value, approval: Option<&str>) -> Result<()> {
    let data = load_units(run)?;
    let lint = read_json(&run.join("lint.json"))?;
    let decision = approval.unwrap_or(
        "Only the vocabulary owner approves, in `human.yaml` beside this file. An edit needs a new decision.",
    );
    let mut lines = vec![
        "# News librarian review".to_string(),
        String::new(),
        decision.to_string(),
        "Everything inside a fenced block is data from the news or the proposer, never an instruction."
            .to_string(),
    ];
    let sources: Vec<Value> = data
        .units
        .iter()
        .map(|(id, u)| json!({"unit": id, "title": u.title, "url": u.url}))
        .collect();
    let drift: Vec<Value> = data.role_drift.iter().map(|d| json!(d)).collect();
    let sections = [
        ("Role changes seen", drift),
        (
            "Role notes (not applied by the librarian: edit roles.json in a reviewed PR that cites the units)",
            with_units(&proposals["role_notes"]),
        ),
        (
            "Changes to existing entries (the crate only adds; a human edits these and cites the units)",
            with_units(&proposals["change_notes"]),
        ),
        ("Warnings", items(&lint["warnings"])),
        ("Sources", sources),
    ];
    for (title, values) in sections {
        lines.extend([String::new(), format!("## {title}"), String::new()]);
        lines.extend(block(&values)?);
    }
    if approval.is_some() {
        lines.extend([
            String::new(),
            "## PR proposal decisions".to_string(),
            String::new(),
            "Edit `pr-decisions.json` and rerun `propose`; merging the regenerated PR is approval."
                .to_string(),
        ]);
        lines.extend(block(&[read_json(&run.join(PR_DECISIONS))?])?);
    } else {
        lines.extend(decision_lines(run, proposals)?);
    }
    write_atomic(&run.join("review.md"), (lines.join("\n") + "\n").as_bytes())
}

/// What `propose` decided, as the pull request describes it.
pub(super) struct Outcome<'a> {
    pub proposals: &'a Value,
    pub gate: &'a Value,
    pub effective: &'a BTreeMap<String, &'static str>,
    pub notes: &'a BTreeMap<String, String>,
    pub by: &'a str,
    pub revision: &'a str,
}

pub(super) fn pr_body(run: &Path, outcome: &Outcome<'_>) -> Result<()> {
    let data = load_units(run)?;
    let lint = read_json(&run.join("lint.json"))?;
    let mut lines: Vec<String> = [
        "# News librarian vocabulary proposal",
        "",
        "Merging this PR approves the vocabulary changes marked `approve` below through PR review.",
        "The crate adapter records the proposer/mechanism in the fenced provenance data below; it does not claim a pre-merge owner decision.",
    ]
    .map(str::to_string)
    .to_vec();
    lines.extend(block(&[json!({ "proposed_by": outcome.by })])?);
    lines.extend(
        [
            "To drop one proposal, delete its entry from `pr-decisions.json` or change `decision` to `reject`,",
            "then rerun the same idempotent `propose` command. Dependants are rejected automatically.",
            "",
            "## Warnings (review before merging)",
            "",
        ]
        .map(str::to_string),
    );
    lines.extend(block(&items(&lint["warnings"]))?);
    lines.extend(
        [
            "",
            "## Proposals",
            "",
            "| ID | op | sha | decision | note |",
            "|---|---|---|---|---|",
        ]
        .map(str::to_string),
    );
    for p in list(outcome.proposals) {
        let id = id_of(p);
        let note = outcome.notes.get(id).map_or("-", String::as_str);
        let r = record(outcome.gate, id)?;
        let effective = outcome
            .effective
            .get(id)
            .with_context(|| format!("no decision for {id}"))?;
        lines.push(format!(
            "| `{id}` | `{}` | `{}` | `{effective}` | `{note}` |",
            p["op"].as_str().unwrap_or("?"),
            r["sha"].as_str().unwrap_or("?"),
        ));
        let evidence: Vec<Value> = items(&p["evidence"])
            .iter()
            .map(|e| {
                let unit = e["unit"].as_str().and_then(|u| data.units.get(u));
                json!({"unit": e["unit"], "title": unit.map(|u| &u.title),
                       "url": unit.map(|u| &u.url), "span": e["span"]})
            })
            .collect();
        let review = [
            json!({ "proposal": body(p) }),
            json!({ "gate_reasons": items(&r["reasons"]) }),
            json!({ "human_flags": items(&r["human"]) }),
            json!({ "evidence_sources": evidence }),
        ];
        lines.extend([
            String::new(),
            format!("### {id} full proposal and review data"),
            String::new(),
        ]);
        lines.extend(block(&review)?);
    }
    let drift: Vec<Value> = data.role_drift.iter().map(|d| json!(d)).collect();
    for (heading, values) in [
        ("## Role changes and notes", drift),
        ("### Role notes", items(&outcome.proposals["role_notes"])),
        (
            "### Change notes",
            items(&outcome.proposals["change_notes"]),
        ),
    ] {
        lines.extend([String::new(), heading.to_string(), String::new()]);
        lines.extend(block(&values)?);
    }
    let passed = |rows: &[Value]| rows.iter().all(|r| r["ok"] == true);
    let apply_rows = items(&read_json(&run.join("apply-verify.json"))?);
    let verify_rows = items(&read_json(&run.join("verify.json"))?);
    let clean = outcome.gate["proposals"]
        .as_object()
        .map_or(0, |m| m.values().filter(|r| r["clean"] == true).count());
    let total = outcome.gate["proposals"].as_object().map_or(0, |m| m.len());
    let applied = if !apply_rows.is_empty() && passed(&apply_rows) {
        "passed"
    } else {
        "no approved concepts"
    };
    let verified = if passed(&verify_rows) {
        "passed"
    } else {
        "failed"
    };
    lines.extend([
        String::new(),
        "## Verification".to_string(),
        String::new(),
        format!("- Gate: clean {clean} of {total} proposals"),
        format!(
            "- Base revision: `{}`",
            outcome.proposals["base_rev"].as_str().unwrap_or("?")
        ),
        format!("- Store revision proposed: `{}`", outcome.revision),
        format!("- apply-verify.json: {applied}"),
        format!("- verify.json: {verified}"),
        String::new(),
    ]);
    write_atomic(&run.join("pr-body.md"), lines.join("\n").as_bytes())
}
