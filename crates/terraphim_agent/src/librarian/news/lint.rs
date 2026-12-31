//! Checks the crate cannot make, because it does not hand proposals to the host.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;
use terraphim_librarian::{Layer, normalise, occurs};

use super::collect::{CONTEXT, Units};
use super::text::{has_hidden, quoted, read_text, whole_word};
use super::tools::Tools;

const OPS: [&str; 12] = [
    "add_term",
    "add_synonym",
    "add_class",
    "add_relation",
    "add_xml_term",
    "add_relation_type",
    "add_norm",
    "add_threshold",
    "add_event",
    "add_requirement",
    "add_field",
    "add_rule",
];

/// Notes lead to hand edits, outside the crate. Each names its subject under this key.
const NOTE_SUBJECTS: [(&str, &str); 2] = [("role_notes", "role"), ("change_notes", "target")];

pub(super) fn load_proposals(path: &Path) -> Result<Value> {
    let value: Value = serde_json::from_str(&read_text(path)?)
        .with_context(|| format!("{}: proposals are written as JSON", path.display()))?;
    if !value["base_rev"].is_string() || !value["proposals"].is_array() {
        bail!("{}: needs base_rev and a proposals list", path.display());
    }
    Ok(value)
}

/// The proposals of a loaded file.
pub(super) fn list(file: &Value) -> &[Value] {
    file["proposals"].as_array().map_or(&[], Vec::as_slice)
}

pub(super) fn id_of(proposal: &Value) -> &str {
    proposal["id"].as_str().unwrap_or("?")
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn proposed_keys(p: &Value) -> Vec<&str> {
    match p["op"].as_str() {
        Some("add_term") => std::iter::once(p["term"]["label"].as_str().unwrap_or_default())
            .chain(strings(&p["term"]["synonyms"]))
            .collect(),
        Some("add_synonym") => vec![p["synonym"].as_str().unwrap_or_default()],
        _ => Vec::new(),
    }
}

/// The crate never sees a note, so this is the only check that one names the news it came from.
fn note_errors(file: &Value, units: &Units, roles: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let known: BTreeSet<&str> = roles["roles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["shortname"].as_str())
        .collect();
    for (field, subject) in NOTE_SUBJECTS {
        let Some(value) = file.get(field) else {
            continue;
        };
        let Some(notes) = value.as_array() else {
            errors.push(format!(
                "{field} is a list of records; use [] when there is none"
            ));
            continue;
        };
        let fields = BTreeSet::from([subject, "change", "rationale"]);
        for (number, note) in notes.iter().enumerate() {
            let at = format!("{field} {}", number + 1);
            let Some(map) = note.as_object() else {
                errors.push(format!("{at} is not a record"));
                continue;
            };
            let held: BTreeSet<&str> = map
                .keys()
                .map(String::as_str)
                .filter(|k| *k != "evidence")
                .collect();
            let text = |k: &&str| note[*k].as_str().is_some_and(|v| !v.trim().is_empty());
            if held != fields || !fields.iter().all(text) {
                errors.push(format!(
                    "{at} needs the fields {subject}, change, rationale (text) and evidence, and no others"
                ));
            } else if field == "role_notes" && note["change"] != "new-role" {
                let role = note["role"].as_str().unwrap_or_default();
                if !known.contains(role) {
                    errors.push(format!("{at}: {} is not a recorded role", quoted(role)));
                }
            }
            let Some(evidence) = note["evidence"].as_array().filter(|e| !e.is_empty()) else {
                errors.push(format!("{at} needs evidence: a list of units and spans"));
                continue;
            };
            for e in evidence {
                let pair = e
                    .as_object()
                    .filter(|m| m.len() == 2)
                    .and_then(|m| Some((m.get("unit")?.as_str()?, m.get("span")?.as_str()?)));
                let Some((unit, span)) = pair else {
                    errors.push(format!(
                        "{at}: each item of evidence is a unit and a span, both text"
                    ));
                    continue;
                };
                match units.get(unit) {
                    None => errors.push(format!(
                        "{at}: evidence cites unknown unit {}",
                        quoted(unit)
                    )),
                    Some(u) if u.context != CONTEXT || !occurs(span, &u.text) => {
                        let short: String = span.chars().take(60).collect();
                        errors.push(format!("{at}: span not in {unit}: {}", quoted(&short)));
                    }
                    Some(_) => {}
                }
            }
        }
    }
    errors
}

fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Returns (errors that stop the gate, warnings for the human).
pub(super) fn lint(
    file: &Value,
    units: &Units,
    roles: &Value,
    tools: &Tools,
    layer: &Layer,
) -> Result<(Vec<String>, Vec<String>)> {
    let (mut errors, mut warnings) = (Vec::new(), Vec::new());
    let mut held: BTreeMap<String, &str> = BTreeMap::new();
    for (id, concept) in &layer.concepts {
        for key in concept.keys() {
            held.entry(normalise(key)).or_insert(id);
        }
    }
    let usable = Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]*$")?;
    let text_of = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    if has_hidden(file) {
        errors.push("proposals hold invisible or control characters".to_string());
    }
    for p in list(file) {
        let pid = p.get("id").map_or_else(|| "?".to_string(), text_of);
        let shown = quoted(&pid);
        if !usable.is_match(&pid) {
            errors.push(format!("{shown} is not a usable proposal id"));
        }
        if !p["op"].as_str().is_some_and(|op| OPS.contains(&op)) {
            let op = p["op"].as_str().map_or_else(|| "None".to_string(), quoted);
            errors.push(format!("{shown}: unknown op {op}"));
        }
        for ident in [&p["term"]["id"], &p["class"]] {
            if !ident.is_null() && !usable.is_match(&text_of(ident)) {
                errors.push(format!(
                    "{pid}: {} is not a usable id",
                    quoted(&text_of(ident))
                ));
            }
        }
        let mut spans = Vec::new();
        for e in p["evidence"].as_array().into_iter().flatten() {
            let unit = e["unit"].as_str();
            if !unit.is_some_and(|u| units.contains_key(u)) {
                errors.push(format!(
                    "{pid}: evidence cites unknown unit {}",
                    unit.unwrap_or("None")
                ));
            }
            spans.push(normalise(e["span"].as_str().unwrap_or_default()));
        }
        let synonyms: Vec<&str> = if p["op"] == "add_term" {
            strings(&p["term"]["synonyms"]).collect()
        } else {
            proposed_keys(p)
        };
        for synonym in synonyms {
            if synonym != synonym.to_lowercase() {
                errors.push(format!(
                    "{pid}: synonym {} must be lower case; the crate refuses it otherwise",
                    quoted(synonym)
                ));
            }
        }
        for key in proposed_keys(p) {
            let key = normalise(key);
            let shown = quoted(&key);
            if !spans.iter().any(|s| whole_word(&key, s)) {
                warnings.push(format!(
                    "{pid}: {shown} is the proposer's wording; the cited text does not say it"
                ));
            }
            if let Some(canonical) = tools.thesaurus.get(&key) {
                let file = tools.sources.get(canonical).map_or("?", String::as_str);
                warnings.push(format!(
                    "{pid}: {shown} is already known as {} ({})",
                    quoted(canonical),
                    basename(file)
                ));
            } else if let Some(concept) = held.get(&key) {
                warnings.push(format!(
                    "{pid}: {shown} is already in the news layer as {concept}"
                ));
            } else {
                let files = tools.files_with(&key)?;
                if !files.is_empty() {
                    let names: Vec<String> = files.iter().take(3).map(|f| basename(f)).collect();
                    warnings.push(format!(
                        "{pid}: {shown} is mentioned in {}",
                        names.join(", ")
                    ));
                }
            }
        }
    }
    errors.extend(note_errors(file, units, roles));
    Ok((errors, warnings))
}
