//! Exact role terms are resolved before retrieval. The graph still scores
//! documents, but a related node cannot outrank direct evidence.
use regex::Regex;
use std::{cmp::Reverse, collections::HashSet};
use terraphim_types::{Document, NormalizedTerm, NormalizedTermValue, Thesaurus};

pub(super) fn lookup<'a>(dictionary: &'a Thesaurus, query: &str) -> Option<&'a NormalizedTerm> {
    let key = NormalizedTermValue::from(query);
    dictionary
        .get(&key)
        .or_else(|| {
            // Older JSON vocabularies can contain unnormalised keys.
            dictionary
                .keys()
                .filter(|candidate| candidate.as_str().to_lowercase() == key.as_str())
                .min()
                .and_then(|candidate| dictionary.get(candidate))
        })
        .filter(|t| !t.value.as_str().is_empty())
}

/// A librarian file is named for its stable key. Its heading supplies the
/// phrase used in source documents, which need not resemble the key.
pub(super) fn additional_label(term: &NormalizedTerm) -> Option<NormalizedTermValue> {
    let label = NormalizedTermValue::from(term.display());
    (!label.as_str().is_empty() && label != term.value).then_some(label)
}

fn literal_pattern(term: &str) -> String {
    let edge = |c: Option<char>| match c {
        Some(ch) if ch.is_alphanumeric() || ch == '_' => r"\b",
        _ => "",
    };
    format!(
        "(?i){}{}{}",
        edge(term.chars().next()),
        regex::escape(term),
        edge(term.chars().next_back())
    )
}

fn literal(term: &str) -> Result<Regex, regex::Error> {
    Regex::new(&literal_pattern(term))
}

fn passage<'d>(doc: &'d Document, pattern: &Regex) -> Option<&'d str> {
    // A generated description may cut off the match. Prefer the source line.
    let select = |text: &'d str| {
        text.lines()
            .map(str::trim)
            .filter(|line| pattern.is_match(line))
            .max_by_key(|line| line.len().min(240))
    };
    select(&doc.body).or_else(|| doc.description.as_deref().and_then(select))
}

fn focus<'a>(line: &'a str, pattern: &Regex, budget: usize) -> &'a str {
    let Some(hit) = pattern.find(line) else {
        return line;
    };
    if hit.end() < budget {
        return line;
    }
    let before = budget.saturating_sub(hit.len()) / 2;
    let start = line.ceil_char_boundary(hit.start().saturating_sub(before));
    &line[start..]
}

pub(super) fn is_identifier(query: &str) -> bool {
    query.chars().all(char::is_alphanumeric)
        && query.bytes().any(|b| b.is_ascii_digit())
        && query.chars().any(char::is_alphabetic)
}

/// Only a number attached immediately to this identifier is evidence of a
/// revision. A date, another record or a nearby search example is insufficient.
fn revision_pattern(query: &str) -> Option<Regex> {
    if !is_identifier(query) {
        return None;
    }
    Regex::new(&format!(
        r"(?i)(?:^|[^\w-]){}(?:,\s*|\s+)(?:revision|rev\.?|version)\s+([0-9]+)\b",
        regex::escape(query)
    ))
    .ok()
}

fn revision_line<'a>(text: &'a str, pattern: &Regex) -> Option<((u64, bool), &'a str)> {
    text.lines()
        .filter_map(|line| {
            pattern
                .captures_iter(line)
                .filter_map(|capture| {
                    let digits = capture.get(1)?;
                    if line[digits.end()..]
                        .strip_prefix('.')
                        .is_some_and(|s| s.starts_with(char::is_numeric))
                    {
                        return None;
                    }
                    let number = digits.as_str().parse::<u64>().ok()?;
                    // An amendment heading directly before the record breaks a tie
                    // with commentary quoting the same revision.
                    let prefix = line[..capture.get(0)?.start()].trim_end_matches([' ', '|', ':']);
                    let heading = prefix
                        .rsplit(['|', '.', '!', '?', ';'])
                        .next()
                        .unwrap_or_default();
                    let amended = heading
                        .split(|ch: char| !ch.is_alphanumeric())
                        .any(|word| word.eq_ignore_ascii_case("amendment"));
                    Some(((number, amended), line.trim()))
                })
                .max_by_key(|(key, _)| *key)
        })
        .max_by_key(|(key, _)| *key)
}

/// Preserve arbitrary patterns, partial matches and graph scores. A plain
/// literal with no graph score can still supply an informative preview.
pub(super) fn focus_literal(docs: &mut [Document], query: &str, budget: usize) {
    if query.is_empty() || regex::escape(query) != query {
        return;
    }
    let Ok(pattern) = literal(query) else {
        return;
    };
    let revision = revision_pattern(query);
    let mut revisions = std::collections::HashMap::new();
    for doc in docs.iter_mut() {
        if let Some((key, line)) = revision
            .as_ref()
            .and_then(|re| revision_line(&doc.body, re))
        {
            revisions.insert(doc.id.clone(), key);
            doc.description = Some(focus(line, &pattern, budget).to_owned());
        } else if let Some(line) = passage(doc, &pattern) {
            doc.description = Some(focus(line, &pattern, budget).to_owned());
        }
    }
    if docs.iter().all(|d| d.rank.unwrap_or_default() == 0) {
        docs.sort_by_cached_key(|d| {
            (
                Reverse(revisions.get(&d.id).copied()),
                Reverse(pattern.find_iter(&d.body).count()),
                d.id.clone(),
            )
        });
    }
}

pub(super) fn rank(
    documents: Vec<Document>,
    canonical: &str,
    label: Option<&NormalizedTermValue>,
    original: &str,
    include_pinned: bool,
    limit: usize,
    budget: usize,
) -> Result<Vec<Document>, regex::Error> {
    // Both spellings are direct evidence. Compare their original graph
    // scores in the same tier before considering alias-only passages.
    let concept = match label {
        Some(label) => Regex::new(&format!(
            "{}|{}",
            literal_pattern(canonical),
            literal_pattern(label.as_str())
        ))?,
        None => literal(canonical)?,
    };
    let alias = literal(original)?;
    let mut hits = Vec::new();
    for mut doc in documents {
        let mut priority = 2;
        if let Some(line) = passage(&doc, &concept) {
            priority = 0;
            doc.description = Some(focus(line, &concept, budget).to_owned());
        } else if let Some(line) = passage(&doc, &alias) {
            priority = 1;
            doc.description = Some(focus(line, &alias, budget).to_owned());
        } else if !include_pinned
            && doc.rank.unwrap_or_default() == 0
            && !concept.is_match(&doc.title)
            && !alias.is_match(&doc.title)
        {
            continue;
        }
        hits.push((priority, doc));
    }
    hits.sort_by_cached_key(|(priority, doc)| {
        (
            *priority,
            Reverse(doc.rank.unwrap_or_default()),
            doc.id.clone(),
        )
    });
    let mut seen = HashSet::new();
    Ok(hits
        .into_iter()
        .map(|(_, d)| d)
        .filter(|doc| seen.insert(doc.id.clone()))
        .take(limit)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_heading_must_supply_a_distinct_nonempty_phrase() {
        let term = NormalizedTerm::new(42, "станция".into());
        assert!(additional_label(&term).is_none());
        for heading in ["", "   ", " СТАНЦИЯ "] {
            assert!(additional_label(&term.clone().with_display_value(heading.into())).is_none());
        }
        let label = additional_label(&term.with_display_value("  C++ (Rail)  ".into())).unwrap();
        assert_eq!(label.as_str(), "c++ (rail)");
        let docs = [
            ("alias", "access", 100),
            ("id", "станция", 10),
            ("label", "C++ (Rail)", 50),
            ("partial", "CCC Rail", 0),
        ]
        .map(|(id, body, score)| Document {
            id: id.into(),
            body: body.into(),
            rank: Some(score),
            ..Default::default()
        });
        let hits = rank(
            docs.to_vec(),
            "станция",
            Some(&label),
            "access",
            false,
            4,
            120,
        )
        .unwrap();
        assert_eq!(
            hits.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            ["label", "id", "alias"]
        );
    }

    #[test]
    fn highest_attached_revision_beats_mentions_but_never_a_stronger_score() {
        let mut docs = [
            ("excerpt", "M27 version 10 appears in this summary."),
            ("old", "M27 rev. 9. M27. M27. M27. X27 revision 20."),
            (
                "record",
                "| Entry | M27 revision 1 |\n| Amendment, 3 June | M27, revision 10. New timing. |",
            ),
        ]
        .map(|(id, body)| Document {
            id: id.into(),
            body: body.into(),
            ..Default::default()
        });
        focus_literal(&mut docs, "m27", 120);
        assert_eq!(docs[0].id, "record");
        assert_eq!(
            docs[0].description.as_deref(),
            Some("| Amendment, 3 June | M27, revision 10. New timing. |")
        );
        assert_eq!(docs[1].id, "excerpt");
        docs.swap(0, 2);
        docs[0].rank = Some(90);
        focus_literal(&mut docs, "M27", 120);
        assert_eq!(docs[0].id, "old");
        assert_eq!(docs[0].rank, Some(90));
    }

    #[test]
    fn revision_needs_the_same_identifier_and_a_numeric_tag() {
        let re = revision_pattern("x42").unwrap();
        for text in [
            "X420 revision 6",
            "XX42 revision 4",
            "X42. Y43 revision 2",
            "X42 revision 4a",
            "X42 revision 22.3",
            "X42 revision 18446744073709551616",
            "AA-X42 revision 2",
        ] {
            assert!(revision_line(text, &re).is_none(), "{text}");
        }
        for query in ["example", "23", "x42 revision", "x42.*"] {
            assert!(revision_pattern(query).is_none());
        }
    }

    #[test]
    fn an_earlier_sentence_cannot_mark_a_quotation_as_an_amendment() {
        let pattern = revision_pattern("ж37").unwrap();
        let record = "| Amendment, 12 April | Ж37,revision 8. Entry closed. |";
        let quotation = "The amendment stands. Read Ж37 revision 8.";
        let text = format!("{record}\n{quotation}");
        assert_eq!(revision_line(&text, &pattern), Some(((8, true), record)));
        assert_eq!(
            revision_line(quotation, &pattern),
            Some(((8, false), quotation))
        );
    }

    #[test]
    fn unicode_alias_resolves_only_as_a_complete_query() {
        let mut dictionary = Thesaurus::new("test".into());
        dictionary.insert(
            "план б".into(),
            NormalizedTerm::new(1, "alternative".into()),
        );
        assert_eq!(
            lookup(&dictionary, "ПЛАН Б").unwrap().value.as_str(),
            "alternative"
        );
        assert!(lookup(&dictionary, "план большой").is_none());
    }

    #[test]
    fn mixed_case_json_keys_survive_normalisation() {
        let dictionary: Thesaurus = serde_json::from_str(
            r#"{"name":"Travel","data":{"План Б":{"id":1,"nterm":"alternative"}}}"#,
        )
        .unwrap();
        assert_eq!(lookup(&dictionary, "план б").unwrap().id, 1);
    }

    #[test]
    fn zero_score_literal_uses_frequency_and_keeps_late_unicode_hits() {
        let mut docs = [
            Document {
                id: "a".into(),
                body: "D43".into(),
                ..Default::default()
            },
            Document {
                id: "b".into(),
                body: format!("{} D43 and D43", "語".repeat(150)),
                ..Default::default()
            },
        ];
        focus_literal(&mut docs, "D43", 120);
        assert_eq!(docs[0].id, "b");
        assert!(docs[0].description.as_ref().unwrap().len() < 120);
        assert!(docs[0].description.as_ref().unwrap().contains("D43"));
        assert_eq!(docs[0].rank, None);
    }

    #[test]
    fn source_line_beats_description_substrings_and_high_scoring_aliases() {
        let docs = vec![
            Document {
                id: "related".into(),
                rank: Some(1000),
                body: "indirect relationship".into(),
                ..Default::default()
            },
            Document {
                id: "alias".into(),
                rank: Some(400),
                body: "план Б".into(),
                ..Default::default()
            },
            Document {
                id: "other".into(),
                body: "alternatives".into(),
                ..Default::default()
            },
            Document {
                id: "source".into(),
                rank: Some(3),
                body: format!("{}\nChoose the alternative.", "é".repeat(2100)),
                description: Some("intro".into()),
                ..Default::default()
            },
        ];
        let hits = rank(docs, "alternative", None, "ПЛАН Б", false, 2, 120).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].description.as_deref(),
            Some("Choose the alternative.")
        );
        assert_eq!(hits[1].id, "alias");
    }

    #[test]
    fn punctuation_is_literal_and_ties_are_stable() {
        let docs = ["b", "a", "a"].map(|id| Document {
            id: id.into(),
            body: "C++".into(),
            ..Default::default()
        });
        let hits = rank(docs.to_vec(), "C++", None, "C++", false, 3, 120).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, "a");
        assert!(!literal("C++").unwrap().is_match("CCC"));
    }
}
