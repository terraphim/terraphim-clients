//! The news units as the librarian's sources: candidates, the host's layer checks and the
//! proposer's own searches.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use terraphim_librarian::check::root_of;
use terraphim_librarian::proposal::NO_REVISION;
use terraphim_librarian::{Layer, Proposal, Report, Sources, Store, normalise};

use super::Ctx;
use super::collect::{CONTEXT, Units, load_units};
use super::text::{has_hidden, quoted, relative, safe_json, whole_word, write_json};
use super::tools::Tools;
use crate::librarian::LibrarianHost;

const BOILERPLATE: [&str; 6] = [
    "show hn",
    "ask hn",
    "article url",
    "comments url",
    "tell hn",
    "launch hn",
];

/// The revision at HEAD, or `none` before the first commit.
pub(super) fn head(store: &Path) -> Result<String> {
    Ok(Store::open(store)
        .head()?
        .unwrap_or_else(|| NO_REVISION.to_string()))
}

/// git drops empty folders, and the crate cannot load a revision without its `concepts`.
pub(super) fn restore_empty_folders(store: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let Ok(revisions) = std::fs::read_dir(store.join("revs")) else {
        return Ok(());
    };
    for revision in revisions {
        let folder = revision?.path();
        if folder.join("PARENT").is_file() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder.join("concepts"))?;
        }
    }
    Ok(())
}

/// The layer at HEAD. A revision that is missing or partial is never read as empty.
pub(super) fn current_layer(store: &Path) -> Result<Layer> {
    let rev = head(store)?;
    if rev == NO_REVISION {
        return Ok(Layer::default());
    }
    restore_empty_folders(store)?;
    Store::open(store)
        .load(&rev)
        .with_context(|| format!("revision {rev} is missing or does not match its files"))
}

fn layer_keys(layer: &Layer) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (id, concept) in &layer.concepts {
        for key in concept.keys() {
            out.entry(normalise(key)).or_insert_with(|| id.clone());
        }
    }
    out
}

/// A label that cannot be the name of an exported file.
pub(super) fn bad_label(label: &str) -> bool {
    label.contains(['/', '\\'])
        || label.starts_with('.')
        || label.chars().any(char::is_control)
        || has_hidden(&Value::from(label))
}

fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Per news item: known vocabulary, acronym expansions and phrases that no vocabulary holds.
fn candidates(units: &Units, tools: &Tools, layer: &Layer) -> Result<Vec<Value>> {
    let acronym = Regex::new(
        r"\b((?:[A-Z][\w'-]*[ -](?:(?:of|the|and|for)[ -])?){1,5}[A-Za-z][\w'-]*)\s*\(([A-Z][A-Z0-9]{1,7})\)",
    )?;
    let phrase = Regex::new(
        r"\b(?:[A-Z][A-Za-z0-9]+(?:[ -][A-Z][A-Za-z0-9]+){1,3}|[a-z]{3,}(?:-[a-z]{2,}){1,3})\b",
    )?;
    let article = Regex::new(r"^(?:the|a|an) ")?;
    let bare = |text: &str| article.replace(&normalise(text), "").into_owned();
    let held = layer_keys(layer);
    let mut out = Vec::new();
    for (uid, unit) in units {
        for term in tools.matched(&unit.text)? {
            let canonical = &tools.thesaurus[&term];
            let file = tools.sources.get(canonical).cloned().unwrap_or_default();
            out.push(json!({"kind": "known_term", "unit": uid, "term": term,
                            "canonical": canonical, "file": file}));
        }
        for (term, concept) in &held {
            if whole_word(term, &unit.text) {
                out.push(
                    json!({"kind": "layer_term", "unit": uid, "term": term, "concept": concept}),
                );
            }
        }
        let pairs: BTreeSet<(String, String)> = acronym
            .captures_iter(&unit.original)
            .map(|c| (c[1].to_string(), c[2].to_string()))
            .collect();
        for (long, short) in pairs {
            out.push(
                json!({"kind": "synonym_hint", "unit": uid, "term": bare(&long),
                            "synonym": normalise(&short)}),
            );
        }
        let phrases: BTreeSet<String> = phrase
            .find_iter(&unit.original)
            .map(|m| bare(m.as_str()))
            .collect();
        let unheld = phrases.iter().filter(|p| {
            !BOILERPLATE.contains(&p.as_str())
                && !tools.thesaurus.contains_key(*p)
                && !held.contains_key(*p)
                && unit.text.contains(p.as_str())
        });
        for term in unheld.take(12) {
            let files = tools.files_with(term)?;
            let kind = if files.is_empty() {
                "unknown_phrase"
            } else {
                "mentioned"
            };
            let shown: Vec<String> = files
                .iter()
                .take(3)
                .map(|f| relative(Path::new(f), &tools.root))
                .collect();
            out.push(json!({"kind": kind, "unit": uid, "term": term, "files": shown}));
        }
    }
    Ok(out)
}

pub(super) fn detect(ctx: &Ctx<'_>) -> Result<Value> {
    let root = ctx.root()?;
    let units = load_units(ctx.run())?.units;
    let store = ctx.store()?;
    let layer = current_layer(&store)?;
    let tools = Tools::new(&ctx.vocabulary_dirs(&root)?, &root)?;
    let found = candidates(&units, &tools, &layer)?;
    write_json(
        &ctx.run().join("candidates.json"),
        &json!({"base_rev": head(&store)?, "candidates": found}),
    )?;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for c in &found {
        *counts.entry(c["kind"].as_str().unwrap_or("?")).or_default() += 1;
    }
    let line: Vec<String> = counts.iter().map(|(k, v)| format!("{k}={v}")).collect();
    (ctx.say)(format_args!("candidates {}", line.join("  ")));
    Ok(json!({ "candidates": counts }))
}

#[derive(Serialize)]
#[serde(untagged)]
enum Inspection {
    Term {
        term: String,
        canonical: Option<String>,
        news_layer: Option<String>,
        files: Vec<String>,
    },
    Sentence {
        sentence: String,
        matched: Vec<String>,
    },
}

/// The proposer's own searches, against the same vocabulary as `detect`, `check` and the gate.
pub(super) fn inspect(ctx: &Ctx<'_>, terms: &[String], sentences: &[String]) -> Result<Value> {
    let root = ctx.root()?;
    if terms.is_empty() && sentences.is_empty() {
        bail!("pass --term, --sentence or both");
    }
    let held = layer_keys(&current_layer(&ctx.store()?)?);
    let tools = Tools::new(&ctx.vocabulary_dirs(&root)?, &root)?;
    let mut records = Vec::new();
    for term in terms {
        let key = normalise(term);
        records.push(Inspection::Term {
            canonical: tools.thesaurus.get(&key).cloned(),
            news_layer: held.get(&key).cloned(),
            files: tools
                .files_with(&key)?
                .iter()
                .map(|f| relative(Path::new(f), &root))
                .collect(),
            term: key,
        });
    }
    for sentence in sentences {
        records.push(Inspection::Sentence {
            matched: tools.matched(&normalise(sentence))?,
            sentence: sentence.clone(),
        });
    }
    std::fs::create_dir_all(ctx.run())?;
    let mut out = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(ctx.run().join("inspect.jsonl"))?;
    for record in &records {
        let line = safe_json(record)?;
        writeln!(out, "{line}")?;
        (ctx.say)(format_args!("{line}"));
    }
    Ok(serde_json::to_value(&records)?)
}

/// This host's checks of a whole layer. Sorted: the crate compares a stored gate with a fresh one.
fn layer_alarms(layer: &Layer, tools: &Tools) -> Result<Vec<String>> {
    let types = &layer.data.relation_types;
    let mut alarms = BTreeSet::new();
    let mut owners: BTreeMap<String, &str> = BTreeMap::new();
    let mut names: BTreeMap<String, &str> = BTreeMap::new();
    for (id, concept) in &layer.concepts {
        let label = normalise(&concept.label);
        let first = names.entry(concept.label.to_lowercase()).or_insert(id);
        if first != id {
            alarms.insert(format!("label: {id} and {first} would be the same file"));
        }
        if bad_label(&concept.label) {
            alarms.insert(format!(
                "label: {id} cannot be a file name in the exported vocabulary"
            ));
        }
        if concept.context != CONTEXT {
            alarms.insert(format!("context: {id} is not {CONTEXT}"));
        }
        if root_of(&concept.is_a, layer).is_none() {
            alarms.insert(format!(
                "taxonomy: {id} is_a {} reaches no class",
                concept.is_a
            ));
        }
        let keys: Vec<String> = concept.keys().map(normalise).collect();
        let distinct: BTreeSet<&String> = keys.iter().collect();
        if keys.len() != distinct.len() {
            alarms.insert(format!("synonym: {id} repeats a key"));
        }
        for key in distinct {
            let shown = quoted(key);
            if key.chars().count() < 3 {
                alarms.insert(format!(
                    "synonym: {id} key {shown} is too short to match safely"
                ));
            }
            let owner = owners.entry(key.clone()).or_insert(id);
            if *owner != id.as_str() {
                alarms.insert(format!("collision: {shown} names both {owner} and {id}"));
            }
            if let Some(canonical) = tools.thesaurus.get(key)
                && *canonical != label
            {
                let files: BTreeSet<String> =
                    tools.files_with(key)?.iter().map(|f| basename(f)).collect();
                let mut held: Vec<String> = files.into_iter().take(3).collect();
                if held.is_empty() {
                    held.push("no file".to_string());
                }
                alarms.insert(format!(
                    "vocabulary: {shown} already names {} (terraphim-grep: {})",
                    quoted(canonical),
                    held.join(", ")
                ));
            }
        }
        for relation in &concept.relations {
            let (kind, to) = (&relation.kind, &relation.to);
            let target = layer.concepts.get(to);
            if target.is_none() {
                alarms.insert(format!("ontology: {id} {kind} {to}: no such concept"));
            }
            match (types.get(kind), target) {
                (None, _) => {
                    alarms.insert(format!(
                        "ontology: {id} uses undeclared relation type {kind}"
                    ));
                }
                (Some(of), Some(target)) => {
                    for (end, want, at) in [
                        ("domain", &of.domain, &concept.is_a),
                        ("range", &of.range, &target.is_a),
                    ] {
                        if want != "any" && root_of(at, layer) != Some(want.as_str()) {
                            alarms
                                .insert(format!("ontology: {id} {kind} {to}: {end} is not {want}"));
                        }
                    }
                }
                (Some(_), None) => {}
            }
        }
    }
    Ok(alarms.into_iter().collect())
}

/// The in-process host of the librarian crate for news units.
pub(super) struct NewsSources {
    pub units: Units,
    pub tools: Tools,
    failures: RefCell<Vec<String>>,
}

impl NewsSources {
    pub fn new(units: Units, tools: Tools) -> Self {
        Self {
            units,
            tools,
            failures: RefCell::default(),
        }
    }

    /// Fails when any layer check so far could not run. Nothing may be written after that.
    pub fn healthy(&self) -> Result<()> {
        match self.failures.borrow().first() {
            Some(first) => Err(anyhow!(
                "the vocabulary check failed: {first}; the store is unchanged"
            )),
            None => Ok(()),
        }
    }
}

impl Sources for NewsSources {
    fn context(&self, unit: &str) -> Option<&str> {
        self.units.get(unit).map(|u| u.context.as_str())
    }

    fn text(&self, unit: &str) -> Option<&str> {
        self.units.get(unit).map(|u| u.text.as_str())
    }

    fn public(&self, context: &str) -> bool {
        context == CONTEXT
    }

    /// The trait cannot report a failed check, and the crate looks only for alarms that are new.
    /// A failure therefore raises an alarm that no earlier layer can hold, and [`Self::healthy`]
    /// stops the command before it writes.
    fn check(&self, layer: &Layer) -> Report {
        let alarms = layer_alarms(layer, &self.tools).unwrap_or_else(|e| {
            let mut failures = self.failures.borrow_mut();
            failures.push(format!("{e:#}"));
            vec![format!("host check {} failed: {e:#}", failures.len())]
        });
        Report {
            alarms,
            unchecked: Vec::new(),
        }
    }
}

impl LibrarianHost for NewsSources {
    /// No judge is configured: every verdict is stale and every proposal waits for a human.
    fn prompt_sha(&self, _: &Proposal) -> Option<String> {
        Some("no-judge".to_string())
    }
}
