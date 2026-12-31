//! Compare complete findings under one host snapshot. Never publish host prose or source text.
use super::{Host, WireReport};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use terraphim_librarian::{Sources, Store, occurs};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Snapshot {
    inaccessible: BTreeSet<String>,
    links: BTreeMap<String, String>,
    approved_sha256: BTreeMap<String, String>,
    revisions: BTreeMap<String, Metadata>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Metadata {
    roots: BTreeSet<String>,
    superseded: BTreeSet<String>,
    claims: BTreeMap<String, Claim>,
}

#[derive(Deserialize)]
struct Claim {
    subject: String,
    period: String,
    value: String,
}

#[derive(Serialize, PartialOrd, Ord, PartialEq, Eq)]
struct Finding {
    category: &'static str,
    reason: &'static str,
    ids: Vec<String>,
    links: Vec<String>,
    #[serde(skip)]
    message: Option<String>,
}

fn inspect(
    host: &Host,
    snapshot: &Snapshot,
    store: &Store,
    revision: &str,
) -> Result<BTreeSet<Finding>> {
    ensure!(
        revision.len() == 16 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
        "Expected a 16-digit hexadecimal revision"
    );
    let layer = store.load(revision)?;
    let defaults = Metadata::default();
    let meta = snapshot.revisions.get(revision).unwrap_or(&defaults);
    let mut citations = BTreeMap::new();
    let mut connected = BTreeSet::new();
    for (id, c) in &layer.concepts {
        citations.insert(
            format!("concept:{id}"),
            (&c.quote.unit, Some(&c.quote.span), Some(c.context.as_str())),
        );
        if layer.concepts.contains_key(&c.is_a) {
            connected.extend([id.as_str(), c.is_a.as_str()]);
        }
        for relation in &c.relations {
            if layer.concepts.contains_key(&relation.to) {
                connected.extend([id.as_str(), relation.to.as_str()]);
            }
        }
    }
    for norm in layer.data.norms.values() {
        connected.extend(norm.actor.as_deref());
        connected.insert(&norm.action);
        connected.extend(norm.conditions.iter().map(String::as_str));
    }
    connected.extend(layer.data.events.values().map(|event| event.term.as_str()));
    connected.extend(
        layer
            .data
            .fields
            .values()
            .filter_map(|field| field.enum_of.as_deref()),
    );
    for (kind, records) in [
        (
            "norm",
            layer
                .data
                .norms
                .iter()
                .map(|(id, r)| (id, &r.source))
                .collect::<Vec<_>>(),
        ),
        (
            "threshold",
            layer
                .data
                .thresholds
                .iter()
                .map(|(id, r)| (id, &r.source))
                .collect(),
        ),
        (
            "event",
            layer
                .data
                .events
                .iter()
                .map(|(id, r)| (id, &r.source))
                .collect(),
        ),
        (
            "requirement",
            layer
                .data
                .requirements
                .iter()
                .map(|(id, r)| (id, &r.source))
                .collect(),
        ),
    ] {
        for (id, cite) in records {
            citations.insert(format!("{kind}:{id}"), (&cite.unit, Some(&cite.span), None));
        }
    }
    // An XML term cites whole units. Its label is source text, so the units identify it.
    for term in &layer.data.xml_terms {
        // One prefix for each role: unit ids are free text, so joining two could collide.
        citations.insert(format!("xml_term:{}", term.unit), (&term.unit, None, None));
        if let Some(unit) = &term.points_to {
            citations.insert(format!("xml_points_to:{unit}"), (unit, None, None));
        }
    }
    let mut findings = BTreeSet::new();
    for id in meta.superseded.iter().chain(meta.claims.keys()) {
        ensure!(citations.contains_key(id), "Unknown audit record ID");
    }
    ensure!(
        meta.roots.iter().all(|id| layer.concepts.contains_key(id)),
        "Unknown audit root"
    );
    if !snapshot.revisions.contains_key(revision) {
        findings.insert(Finding {
            category: "unchecked",
            reason: "revision metadata absent",
            ids: vec![],
            links: vec![],
            message: None,
        });
    }
    let mut claims = BTreeMap::<_, Vec<_>>::new();
    for (id, (unit, span, expected)) in citations {
        let context = host.context(unit);
        let restricted = snapshot.inaccessible.contains(unit)
            || context.is_some_and(|c| !host.public(c))
            || expected.is_some_and(|c| !host.public(c));
        let readable = !restricted && context.is_some();
        let links = snapshot
            .links
            .get(unit)
            .filter(|link| {
                readable && link.starts_with("https://") && !link.chars().any(char::is_control)
            })
            .cloned()
            .into_iter()
            .collect::<Vec<_>>();
        // An XML record is named by its unit key, which is source text and may name a withheld
        // document. The key is shown only for a unit the host holds and lets the reviewer read:
        // an absent unit has no context to show that it was public. Others are shown by a digest,
        // stable between revisions.
        let shown = match id.split_once(':') {
            Some((role @ ("xml_term" | "xml_points_to"), key)) if !readable => {
                format!("{role}_ref:{:x}", Sha256::digest(key))
            }
            _ => id.clone(),
        };
        let mut add = |category, reason| {
            findings.insert(Finding {
                category,
                reason,
                ids: vec![shown.clone()],
                links: links.clone(),
                message: None,
            });
        };
        if meta.superseded.contains(&id) {
            add("failure", "explicitly superseded");
        }
        // A fact about the layer, so it does not depend on the state of the source.
        if let Some(key) = id.strip_prefix("concept:")
            && !connected.contains(key)
            && !meta.roots.contains(key)
        {
            add("suggestion", "disconnected concept");
        }
        if restricted {
            add("unchecked", "source inaccessible");
            continue;
        }
        let Some(text) = host.text(unit) else {
            add("failure", "source missing");
            continue;
        };
        if expected.is_some_and(|c| Some(c) != context) {
            add("failure", "source context changed");
            continue;
        }
        if span.is_some_and(|span| !occurs(span, text)) {
            add("failure", "span missing");
        }
        if !snapshot.approved_sha256.contains_key(unit) {
            add("unchecked", "approval hash absent");
        }
        if snapshot
            .approved_sha256
            .get(unit)
            .is_some_and(|hash| *hash != format!("{:x}", Sha256::digest(text)))
        {
            add("failure", "source changed since approval");
        }
        if let Some(claim) = meta
            .claims
            .get(&id)
            .filter(|c| !c.subject.trim().is_empty() && !c.period.trim().is_empty())
        {
            claims
                .entry((context, &claim.subject, &claim.period))
                .or_default()
                .push((id, &claim.value, links));
        }
    }
    for group in claims.values() {
        for (i, (id, value, links)) in group.iter().enumerate() {
            for (other, other_value, other_links) in &group[..i] {
                if value != other_value {
                    findings.insert(Finding {
                        category: "possible_conflict",
                        reason: "different values for the same subject, context and period",
                        ids: vec![other.clone(), id.clone()],
                        links: other_links.iter().chain(links).cloned().collect(),
                        message: None,
                    });
                }
            }
        }
    }
    let report: WireReport = host.ask("check", &layer)?;
    for (category, reason, messages) in [
        ("failure", "host alarm", report.alarms),
        ("unchecked", "host check incomplete", report.unchecked),
    ] {
        for message in messages {
            findings.insert(Finding {
                category,
                reason,
                ids: vec![],
                links: vec![],
                message: Some(message),
            });
        }
    }
    Ok(findings)
}

pub(super) fn run(
    host: &Host,
    store: &Store,
    revision: &str,
    since: Option<&str>,
) -> Result<Value> {
    let snapshot = if host.hello.audit.is_null() {
        Snapshot::default()
    } else {
        serde_json::from_value(host.hello.audit.clone())
            .map_err(|_| anyhow::anyhow!("Invalid audit metadata"))?
    };
    let current = inspect(host, &snapshot, store, revision)?;

    let previous = since
        .map(|rev| inspect(host, &snapshot, store, rev))
        .transpose()?;
    host.reply
        .line(format_args!("Audit of revision {revision}"));
    for finding in &current {
        let change = if previous.as_ref().is_some_and(|p| !p.contains(finding)) {
            "appeared "
        } else {
            ""
        };
        host.reply.line(format_args!(
            "{change}{}: {} {:?} {:?}",
            finding.category, finding.reason, finding.ids, finding.links
        ));
    }
    let comparison=since.zip(previous).map(|(baseline,p)| {
        host.reply.line(format_args!("Compared with {baseline}"));
        for f in p.difference(&current) {
            host.reply.line(format_args!("cleared {}: {} {:?} {:?}",f.category,f.reason,f.ids,f.links));
        }
        json!({"revision":baseline,"appeared":current.difference(&p).collect::<Vec<_>>(),"cleared":p.difference(&current).collect::<Vec<_>>()})
    });
    Ok(json!({"revision":revision,"findings":current,"comparison":comparison}))
}
