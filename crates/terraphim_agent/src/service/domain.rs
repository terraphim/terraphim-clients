//! A domain model declares typed links. Check whether its matched terms
//! share an undirected component, independently of document co-occurrence.
use super::TuiService;
use anyhow::{Context, Result, ensure};
use serde::{
    Deserialize, Serialize,
    de::{Error, MapAccess, Visitor},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
};
use terraphim_types::{NormalizedTermValue, RoleName};

#[derive(Deserialize)]
struct Term {
    label: String,
}
#[derive(Deserialize)]
struct Link {
    from: String,
    to: String,
}
#[derive(Deserialize)]
struct Domain {
    #[serde(deserialize_with = "unique_terms")]
    terms: BTreeMap<String, Term>,
    relationships: Vec<Link>,
}

// Standard map deserialisation silently replaces an earlier definition.
fn unique_terms<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, Term>, D::Error> {
    struct Terms;
    impl<'de> Visitor<'de> for Terms {
        type Value = BTreeMap<String, Term>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map of unique term identifiers")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut terms = BTreeMap::new();
            while let Some((id, term)) = map.next_entry::<String, Term>()? {
                if id.trim().is_empty() || terms.insert(id.clone(), term).is_some() {
                    return Err(A::Error::custom(format!(
                        "empty or repeated term identifier: {id}"
                    )));
                }
            }
            Ok(terms)
        }
    }
    d.deserialize_map(Terms)
}

/// Component membership of the matched terms, with counts for the entire model.
#[derive(Serialize)]
pub struct DomainConnectivity {
    pub connected: bool,
    pub matched_terms: Vec<String>,
    pub message: &'static str,
    pub mode: &'static str,
    pub term_count: usize,
    pub relationship_count: usize,
    pub component_count: usize,
}

impl TuiService {
    /// Check reachability via explicit relationships without modifying search rank.
    ///
    /// # Errors
    /// Returns an error if the model cannot be linked to distinct native role
    /// concepts, an endpoint is unknown or the text matches no model term.
    pub async fn domain_connectivity(
        &self,
        role: &RoleName,
        path: &Path,
        text: &str,
    ) -> Result<DomainConnectivity> {
        let bytes =
            std::fs::read(path).with_context(|| format!("Cannot read {}", path.display()))?;
        let domain: Domain = serde_json::from_slice(&bytes)?;
        let graph = self
            .config_state
            .roles
            .get(role)
            .context("Role graph unavailable")?;
        // The shared role graph has an existing read API. Copy term identities
        // only and release the guard before traversing the local adjacency map.
        let (ids, matched) = {
            let graph = graph.lock().await;
            let mut ids = BTreeMap::new();
            let mut labels = BTreeMap::new();
            for (key, term) in &domain.terms {
                let label = NormalizedTermValue::from(term.label.as_str());
                ensure!(!label.as_str().is_empty(), "Empty label for {key}");
                let id = graph
                    .thesaurus
                    .get(&label)
                    .with_context(|| format!("Unknown label for {role}: {label}"))?
                    .id;
                ensure!(
                    labels.insert(id, label.to_string()).is_none(),
                    "Repeated role concept: {label}"
                );
                ids.insert(key, id);
            }
            let mut seen = BTreeSet::new();
            let mut matched = Vec::new();
            for id in graph.find_matching_node_ids(text) {
                // A role can recognise concepts outside the supplied domain.
                let Some(label) = labels.get(&id) else {
                    continue;
                };
                if seen.insert(id) {
                    matched.push((id, label.clone()));
                }
            }
            ensure!(!matched.is_empty(), "No domain terms matched");
            (ids, matched)
        };
        let mut neighbours: BTreeMap<u64, Vec<u64>> =
            ids.values().map(|&id| (id, vec![])).collect();
        for link in &domain.relationships {
            let endpoint = |key: &String| {
                ids.get(key)
                    .copied()
                    .with_context(|| format!("Unknown relationship endpoint: {key}"))
            };
            let a = endpoint(&link.from)?;
            let b = endpoint(&link.to)?;
            neighbours.entry(a).or_default().push(b);
            neighbours.entry(b).or_default().push(a);
        }
        let mut component = BTreeMap::new();
        let mut count = 0;
        for &start in neighbours.keys() {
            if component.contains_key(&start) {
                continue;
            }
            count += 1;
            let mut stack = vec![start];
            while let Some(node) = stack.pop() {
                if let std::collections::btree_map::Entry::Vacant(entry) = component.entry(node) {
                    entry.insert(count);
                    stack.extend(&neighbours[&node]);
                }
            }
        }
        let connected = matched
            .iter()
            .all(|(id, _)| component[id] == component[&matched[0].0]);
        Ok(DomainConnectivity {
            connected,
            matched_terms: matched.into_iter().map(|(_, label)| label).collect(),
            message: if connected {
                "The matched terms share a domain component."
            } else {
                "The matched terms span separate domain components."
            },
            mode: "domain_component",
            term_count: ids.len(),
            relationship_count: domain.relationships.len(),
            component_count: count,
        })
    }
}
