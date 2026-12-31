//! `preview` and `export`: one KG file per concept, checked for retrieval.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use terraphim_librarian::{Layer, normalise};

use super::Ctx;
use super::lint::{list, load_proposals};
use super::publish::{Plan, disjoint, is_reachable, lock_store, mirror_tree, publish, resolve};
use super::sources::{bad_label, current_layer, head};
use super::text::{quoted, read_json, write_atomic, write_json};
use super::verify;

pub(super) const MANIFEST: &str = ".news-librarian-export.json";

/// What an exported file says about one concept.
#[derive(Debug, Clone, Default)]
pub(super) struct Entry {
    label: String,
    synonyms: Vec<String>,
    context: String,
    is_a: String,
    source: String,
    relations: Vec<(String, String)>,
}

pub(super) fn layer_entries(layer: &Layer) -> BTreeMap<String, Entry> {
    layer
        .concepts
        .iter()
        .map(|(id, c)| {
            let entry = Entry {
                label: c.label.clone(),
                synonyms: c.synonyms.clone(),
                context: c.context.clone(),
                is_a: c.is_a.clone(),
                source: c.quote.unit.clone(),
                relations: c
                    .relations
                    .iter()
                    .map(|r| (r.kind.clone(), r.to.clone()))
                    .collect(),
            };
            (id.clone(), entry)
        })
        .collect()
}

fn field(value: &Value, key: &str) -> Result<String> {
    value[key]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow!("a proposal has no {key}"))
}

fn relation(value: &Value) -> Result<(String, String)> {
    Ok((field(value, "type")?, field(value, "to")?))
}

/// What the layer would hold if these term, synonym and relation proposals were approved.
pub(super) fn proposed_concepts(
    proposals: &[&Value],
    layer: &Layer,
) -> Result<BTreeMap<String, Entry>> {
    let mut concepts = layer_entries(layer);
    for p in proposals {
        match p["op"].as_str() {
            Some("add_term") => {
                let term = &p["term"];
                let entry = Entry {
                    label: field(term, "label")?,
                    synonyms: term["synonyms"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect(),
                    context: field(term, "context")?,
                    is_a: field(term, "is_a")?,
                    source: field(&term["definition"], "unit")?,
                    relations: term["relations"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(relation)
                        .collect::<Result<_>>()?,
                };
                concepts.insert(field(term, "id")?, entry);
            }
            Some("add_synonym") => {
                if let Some(c) = p["term_id"].as_str().and_then(|id| concepts.get_mut(id)) {
                    c.synonyms.push(field(p, "synonym")?);
                }
            }
            Some("add_relation") => {
                if let Some(c) = p["term_id"].as_str().and_then(|id| concepts.get_mut(id)) {
                    c.relations.push(relation(&p["relation"])?);
                }
            }
            _ => {}
        }
    }
    Ok(concepts)
}

/// A manifest entry that names one plain file in the export folder.
fn plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(n)) if n == name) && parts.next().is_none()
}

/// Write one KG file per concept, named by its label. The store names files by id, and an id
/// cannot hold spaces, so a search by alias would not reach the label. Returns (key, label).
///
/// Only files that an earlier export listed in its manifest are replaced or removed.
pub(super) fn projection(
    concepts: &BTreeMap<String, Entry>,
    out: &Path,
) -> Result<Vec<(String, String)>> {
    let mut files = BTreeMap::new();
    let (mut keys, mut names) = (Vec::new(), BTreeSet::new());
    for (id, c) in concepts {
        if bad_label(&c.label) || !names.insert(c.label.to_lowercase()) {
            bail!("{id}: label {} cannot be a file name", quoted(&c.label));
        }
        let synonyms = if c.synonyms.is_empty() {
            c.label.clone()
        } else {
            c.synonyms.join(", ")
        };
        let mut lines = vec![
            format!("# {}", c.label),
            String::new(),
            format!("synonyms:: {synonyms}"),
            format!("context:: {}", c.context),
            format!("is_a:: {}", c.is_a),
            format!("source:: {}", c.source),
        ];
        lines.extend(
            c.relations
                .iter()
                .map(|(kind, to)| format!("relation:: {kind} {to}")),
        );
        files.insert(format!("{}.md", c.label), lines.join("\n") + "\n");
        for key in std::iter::once(&c.label).chain(&c.synonyms) {
            keys.push((normalise(key), normalise(&c.label)));
        }
    }
    let manifest = out.join(MANIFEST);
    let owned: BTreeSet<String> = if manifest.is_file() {
        serde_json::from_value(read_json(&manifest)?)
            .with_context(|| manifest.display().to_string())?
    } else {
        BTreeSet::new()
    };
    let others: Vec<&str> = files
        .keys()
        .filter(|n| !owned.contains(*n) && out.join(n).symlink_metadata().is_ok())
        .map(String::as_str)
        .collect();
    if !others.is_empty() {
        bail!(
            "{} already holds files this export did not write: {}",
            out.display(),
            others.join(", ")
        );
    }
    std::fs::create_dir_all(out).with_context(|| out.display().to_string())?;
    for (name, text) in &files {
        write_atomic(&out.join(name), text.as_bytes())?;
    }
    for name in owned
        .iter()
        .filter(|n| !files.contains_key(*n) && plain_name(n))
    {
        match std::fs::remove_file(out.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| out.join(name).display().to_string()),
        }
    }
    write_json(&manifest, &files.keys().collect::<Vec<_>>())?;
    Ok(keys)
}

pub(super) fn preview(ctx: &Ctx<'_>, proposals: &Path) -> Result<Value> {
    let root = ctx.root()?;
    let file = load_proposals(proposals)?;
    let chosen: Vec<&Value> = list(&file).iter().collect();
    let concepts = proposed_concepts(&chosen, &current_layer(&ctx.store()?)?)?;
    let kg = ctx.run().join("preview-kg");
    let keys = projection(&concepts, &kg)?;
    (ctx.say)(format_args!(
        "preview (NOT approved): {} concepts, {} keys",
        concepts.len(),
        keys.len()
    ));
    let rows = verify::verify_keys(&kg, &keys, &root)?;
    verify::report(ctx, &rows, &ctx.run().join("preview-verify.json"))?;
    Ok(json!({ "concepts": concepts.len(), "keys": keys.len() }))
}

pub(super) fn export(ctx: &Ctx<'_>, out: &Option<std::path::PathBuf>) -> Result<Value> {
    let root = ctx.root()?;
    let store = resolve(&ctx.store()?)?;
    let out = resolve(&ctx.kg_out(out)?)?;
    let run = resolve(ctx.run())?;
    disjoint(&[("--run", &run), ("--store", &store), ("--out", &out)])?;
    let _lock = lock_store(&store)?;
    let revision = head(&store)?;
    if revision == terraphim_librarian::proposal::NO_REVISION {
        bail!("the store has no revision; nothing is approved yet");
    }
    let concepts = layer_entries(&current_layer(&store)?);
    let candidate = tempfile::Builder::new()
        .prefix("news-librarian-export-")
        .tempdir()?;
    let keys = projection(&concepts, candidate.path())?;
    let rows = verify::verify_keys(candidate.path(), &keys, &root)?;
    verify::report(ctx, &rows, &ctx.run().join("verify.json"))?;
    // The whole folder is built aside and swapped in, so a failure leaves it as it was.
    let workspace = tempfile::Builder::new()
        .prefix("news-librarian-export-")
        .tempdir()?;
    let staged = workspace.path().join("out");
    if is_reachable(&out)? {
        mirror_tree(&out, &staged)?;
    }
    projection(&concepts, &staged)
        .with_context(|| format!("cannot export to {}", out.display()))?;
    let pending = publish(&Plan {
        store,
        folders: vec![(staged, out.clone())],
        revision: None,
        head: None,
        obsolete: Vec::new(),
        run: None,
    })?;
    (ctx.say)(format_args!(
        "exported revision {revision} to {}",
        out.display()
    ));
    let reply = json!({ "revision": revision, "out": out });
    Ok(ctx.with_pending(reply, "exported", &pending))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(label: &str) -> BTreeMap<String, Entry> {
        BTreeMap::from([(
            "id".to_string(),
            Entry {
                label: label.to_string(),
                ..Entry::default()
            },
        )])
    }

    #[test]
    fn a_label_cannot_leave_the_export_folder() {
        let dir = tempfile::tempdir().unwrap();
        for label in ["../x", "a/b", "a\\b", ".hidden", "a\nb", "a\u{202e}b"] {
            assert!(projection(&entry(label), dir.path()).is_err(), "{label:?}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_hostile_manifest_removes_nothing_outside_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(dir.path().join("victim"), "keep").unwrap();
        std::fs::write(out.join("old.md"), "old").unwrap();
        std::fs::write(out.join("notes.md"), "handwritten").unwrap();
        let listed = json!(["../victim", dir.path().join("victim"), "old.md"]);
        write_json(&out.join(MANIFEST), &listed).unwrap();
        projection(&entry("fresh"), &out).unwrap();
        assert!(dir.path().join("victim").exists() && out.join("notes.md").exists());
        assert!(!out.join("old.md").exists() && out.join("fresh.md").exists());
        assert!(projection(&entry("notes"), &out).is_err());
        assert_eq!(
            std::fs::read_to_string(out.join("notes.md")).unwrap(),
            "handwritten"
        );
    }
}
