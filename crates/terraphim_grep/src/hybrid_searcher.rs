use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use terraphim_types::Document;

use crate::collector::{Candidate, RootMatches};
#[cfg(feature = "code-search")]
use crate::{
    collector::Collector,
    file_list::{CheckedRoot, ListedFile, PICKER_CAPACITY, empty_picker, list_files, picker_over},
    passages::SearchedRoot,
};

#[derive(Debug, Clone)]
pub struct GrepOptions {
    pub haystack: Haystack,
    pub context_lines: usize,
    pub max_results: usize,
    pub force_rlm: bool,
    pub include_answer: bool,
}

impl Default for GrepOptions {
    fn default() -> Self {
        Self {
            haystack: Haystack::All,
            context_lines: 0,
            max_results: 50,
            force_rlm: false,
            include_answer: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Haystack {
    #[default]
    Code,
    Docs,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievedChunk {
    pub content: String,
    pub source: String,
    pub line_start: Option<usize>,
    pub line_end: Option<usize>,
    pub relevance_score: f64,
    pub haystack: &'static str,
}

impl From<Document> for RetrievedChunk {
    fn from(doc: Document) -> Self {
        Self {
            content: doc.body,
            source: doc.url,
            line_start: None,
            line_end: None,
            relevance_score: doc.rank.unwrap_or(0) as f64,
            haystack: "code",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KgConcept {
    pub id: u64,
    pub name: String,
    pub display_value: Option<String>,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct HybridResults {
    pub code_results: Vec<RetrievedChunk>,
    pub doc_results: Vec<RetrievedChunk>,
    pub kg_concepts: Vec<KgConcept>,
    /// Text files in the searched haystack that were not searched because
    /// they are too large (see `MAX_GREP_FILE_SIZE`), as paths relative to
    /// their search root, sorted.
    pub skipped_files: Vec<String>,
}

/// Whether a search left matching lines out, and how many there are (#676).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SearchTruncation {
    /// True when at least one matching line was found and not returned.
    pub truncated: bool,
    /// Number of matching lines found.
    pub matches_found: usize,
    /// True when the search stopped before it had counted every matching line,
    /// so there are at least `matches_found` of them.
    pub matches_found_is_lower_bound: bool,
    /// Number of matching lines the returned chunks stand for. One chunk stands
    /// for several when their context covers the same lines.
    pub matches_returned: usize,
}

/// What the search for the query as one phrase found.
pub(crate) struct PhraseSearch {
    pub(crate) results: HybridResults,
    pub(crate) truncation: SearchTruncation,
    /// The files that were searched, one entry for each search path that has any
    /// to search.
    #[cfg(feature = "code-search")]
    pub(crate) searched: Vec<SearchedRoot>,
}

impl HybridResults {
    /// The code chunks, then the documentation chunks, each in the order that
    /// the search gave. [`HybridResults::to_chunks_for`] gives one order for both.
    pub fn to_chunks(&self) -> Vec<RetrievedChunk> {
        let mut chunks = Vec::with_capacity(self.code_results.len() + self.doc_results.len());
        chunks.extend(self.code_results.clone());
        chunks.extend(self.doc_results.clone());
        chunks
    }

    /// All chunks in the order that the search for `query` gave: highest
    /// relevance first. If the query names one record, equal scores order by
    /// revision, highest first. Then they order by path and line.
    pub fn to_chunks_for(&self, query: &str) -> Vec<RetrievedChunk> {
        let mut chunks = [self.code_results.as_slice(), &self.doc_results].concat();
        chunks.sort_by(by_relevance_then_place);
        if let Some(id) = record_identifier(query) {
            break_record_ties(&mut chunks, &id, |chunk| chunk);
        }
        chunks
    }

    pub fn total_results(&self) -> usize {
        self.code_results.len() + self.doc_results.len() + self.kg_concepts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.code_results.is_empty() && self.doc_results.is_empty() && self.kg_concepts.is_empty()
    }
}

/// Highest relevance first, then path, then line. Nothing else, such as the
/// modification time or the scan order, takes part (#676).
fn by_relevance_then_place(a: &RetrievedChunk, b: &RetrievedChunk) -> std::cmp::Ordering {
    b.relevance_score
        .total_cmp(&a.relevance_score)
        .then_with(|| a.source.cmp(&b.source))
        .then_with(|| a.line_start.cmp(&b.line_start))
        .then_with(|| a.line_end.cmp(&b.line_end))
}

/// Default weight applied to KG matches when boosting a chunk's relevance score.
/// A weight of 1.0 means a chunk whose path and content fully match the top KG concept
/// can roughly double its rank vs an unmatched chunk with the same base score.
pub const DEFAULT_KG_BOOST_WEIGHT: f64 = 1.0;

/// Bonus for a chunk whose concept match sits on a Markdown heading or a
/// `synonyms::` line: that line defines the concept rather than mentioning it.
/// Kept below one concept's boost so it only separates otherwise equal chunks.
const DEFINING_LINE_BONUS: f64 = 0.5;

/// Upper bound on grep matches ranked for a KG search (#555).
///
/// Ranking happens before the cut to `max_results`, so a small pool would let
/// retrieval order (path, then line) decide which chunks are ever ranked:
/// at `-n 5` the concept's own KG file was often never a candidate. The whole
/// match set is ranked up to this bound, applied per search root. Past it the
/// own file is a candidate only if retrieval order reaches it. 5000 covers every query measured on
/// the 944-file FPF KG with room for case-insensitive alias matching, and keeps
/// ranking to a few thousand short chunks, each scored against at most
/// `KG_RANKING_CONCEPT_LIMIT` concepts.
const KG_CANDIDATE_LIMIT: usize = 5000;

/// Upper bound on KG concepts used to rank chunks (#555). Ranking used to see
/// only the first `max_results` concepts, so a small `-n` also capped the boost.
const KG_RANKING_CONCEPT_LIMIT: usize = 32;

/// Files that define the concepts a query matched, keyed by lowercase file stem.
///
/// A thesaurus entry names its concept's own file twice: `nterm` is the file
/// stem and `url` is the path relative to the KG root. The haystack root need
/// not be the KG root, so files are compared by stem, which both fields give.
#[derive(Debug, Clone, Default)]
pub struct ConceptFiles {
    stems: std::collections::HashSet<String>,
}

impl ConceptFiles {
    /// Collect the own files of the matched `concepts` that are thesaurus terms.
    ///
    /// A lookup per concept, rather than matching the query again, because
    /// matching builds an automaton over the whole thesaurus.
    pub fn from_concepts(concepts: &[KgConcept], thesaurus: &terraphim_types::Thesaurus) -> Self {
        let mut stems = std::collections::HashSet::new();
        for concept in concepts {
            let key = terraphim_types::NormalizedTermValue::from(concept.name.as_str());
            let Some(term) = thesaurus.get(&key) else {
                continue;
            };
            stems.insert(term.value.as_str().trim().to_lowercase());
            if let Some(stem) = term.url.as_deref().and_then(file_stem_lowercase) {
                stems.insert(stem);
            }
        }
        stems.retain(|stem| !stem.is_empty());
        Self { stems }
    }

    /// True when `source` is the own file of a matched concept.
    pub fn contains_source(&self, source: &str) -> bool {
        file_stem_lowercase(source).is_some_and(|stem| self.stems.contains(&stem))
    }
}

fn file_stem_lowercase(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().trim().to_lowercase())
}

/// Compute the KG boost for a single chunk against a set of matched concepts.
///
/// For each concept whose `name` (or `display_value`, if set) is matched by
/// `terraphim_automata` in the chunk's source path or content, the concept's normalised
/// score contributes to the boost. Matches embedded inside a larger alphanumeric word are
/// ignored, so a concept like `auth` does not boost `Author`.
///
/// Why path-and-content: matching only paths misses content-defined concepts (a struct
/// `RetryPolicy` declared in `src/network.rs`); matching only content over-rewards files
/// that mention a concept in passing. Combining the two is a sensible default.
pub fn score_kg_boost(chunk: &RetrievedChunk, concepts: &[KgConcept], weight: f64) -> f64 {
    if concepts.is_empty() || weight <= 0.0 {
        return 0.0;
    }
    let max_concept_score: f64 = concepts.iter().map(|c| c.score).fold(0.0, f64::max);
    if max_concept_score <= 0.0 {
        return 0.0;
    }
    let mut boost = 0.0;
    for c in concepts {
        let needle = concept_needle(c);
        if needle.is_empty() {
            continue;
        }
        if automata_concept_matches(&chunk.source, needle)
            || automata_concept_matches(&chunk.content, needle)
        {
            boost += c.score / max_concept_score;
        }
    }
    (boost * weight).min(weight * concepts.len() as f64)
}

fn concept_needle(concept: &KgConcept) -> &str {
    concept
        .display_value
        .as_deref()
        .unwrap_or(concept.name.as_str())
        .trim()
}

/// True when a concept matches on a line that defines it: a Markdown heading
/// or a `synonyms::` line, as opposed to a body line or a link to it. Only
/// documentation files qualify: in source, a leading `#` is a comment.
fn matches_on_defining_line(chunk: &RetrievedChunk, concepts: &[KgConcept]) -> bool {
    is_doc_path(&chunk.source)
        && chunk
            .content
            .lines()
            .map(str::trim_start)
            .filter(|line| {
                line.starts_with('#')
                    || line
                        .get(..10)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("synonyms::"))
            })
            .any(|line| {
                concepts.iter().any(|c| {
                    let needle = concept_needle(c);
                    !needle.is_empty() && automata_concept_matches(line, needle)
                })
            })
}

pub(crate) fn automata_concept_matches(text: &str, concept: &str) -> bool {
    // Cheap necessary condition: the automaton matches case-insensitively, so a
    // text whose lowercase form lacks the lowercase concept cannot match. This
    // keeps ranking a large KG candidate pool from building an automaton per
    // chunk per concept when most pairs cannot match.
    // Match and check byte offsets on the same string. Lowercasing can
    // change the UTF-8 length of characters before the match.
    let folded_text = text.to_lowercase();
    let folded_concept = concept.to_lowercase();
    let text = folded_text.as_str();
    let concept = folded_concept.as_str();
    if !text.contains(concept) {
        return false;
    }
    let role = terraphim_types::RoleName::new("terraphim-grep-kg-boost");
    let thesaurus = terraphim_automata::thesaurus_from_terms(&role, std::iter::once(concept));
    match terraphim_automata::find_matches(text, &thesaurus, true) {
        Ok(matches) => matches.iter().any(|matched| {
            matched
                .pos
                .is_some_and(|pos| has_concept_boundaries(text, pos))
        }),
        Err(error) => {
            tracing::debug!("KG boost automata match failed for concept {concept:?}: {error}");
            false
        }
    }
}

fn has_concept_boundaries(text: &str, (start, end): (usize, usize)) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
}

fn thesaurus_query_concepts(
    query: &str,
    thesaurus: &terraphim_types::Thesaurus,
    limit: usize,
) -> Vec<KgConcept> {
    match terraphim_automata::find_matches(query, thesaurus, false) {
        Ok(matches) => {
            let mut seen = std::collections::HashSet::new();
            let mut matched_values = std::collections::HashSet::new();
            let mut concepts: Vec<KgConcept> = matches
                .into_iter()
                .filter_map(|matched| {
                    matched_values.insert(matched.normalized_term.value.clone());
                    if !seen.insert(matched.term.clone()) {
                        return None;
                    }
                    Some(KgConcept {
                        id: 0,
                        name: matched.term,
                        display_value: None,
                        score: 1.0,
                    })
                })
                .take(limit)
                .collect();

            for (key, value) in thesaurus.clone().into_iter() {
                if matched_values.contains(&value.value) && seen.insert(key.to_string()) {
                    concepts.push(KgConcept {
                        id: 0,
                        name: key.to_string(),
                        display_value: None,
                        score: 1.0,
                    });
                }
            }

            concepts.sort_by(|a, b| a.name.cmp(&b.name));
            concepts.truncate(limit);
            concepts
        }
        Err(error) => {
            tracing::debug!("Thesaurus query automata match failed for {query:?}: {error}");
            Vec::new()
        }
    }
}

/// Resolve a whole key only. Deserialised JSON keys can retain capitals
/// even though NormalizedTermValue constructors use Unicode lower case.
fn exact_term<'a>(
    query: &str,
    thesaurus: &'a terraphim_types::Thesaurus,
) -> Option<&'a terraphim_types::NormalizedTerm> {
    let key = terraphim_types::NormalizedTermValue::from(query);
    if key.as_str().is_empty() {
        return None;
    }
    thesaurus.get(&key).or_else(|| {
        thesaurus
            .into_iter()
            .filter(|(alias, _)| alias.as_str().to_lowercase() == key.as_str())
            .min_by_key(|(alias, _)| *alias)
            .map(|(_, term)| term)
    })
}

/// Resolve every alias independently of display limits. Compound/free-text
/// queries retain query-parser semantics unless registered as an exact key.
fn exact_query_aliases(query: &str, thesaurus: &terraphim_types::Thesaurus) -> Vec<String> {
    let Some(term) = exact_term(query, thesaurus) else {
        return Vec::new();
    };
    let canonical = &term.value;
    let mut aliases: Vec<String> = thesaurus
        .into_iter()
        .filter(|(_, term)| &term.value == canonical)
        .map(|(alias, _)| alias.to_string())
        .chain(std::iter::once(canonical.to_string()))
        .filter(|alias| !alias.trim().is_empty())
        .collect();
    aliases.sort();
    aliases.dedup();
    aliases
}

/// Grep pattern groups for an exact-term query: the literal query plus every
/// alias, so a thesaurus only ever widens recall. The caller runs one
/// `multi_grep` per group with `smart_case: true` and merges the matches.
///
/// fff-search 0.8.4 has no case flag for `multi_grep`: with `smart_case` it
/// folds ASCII case for the whole set when no pattern contains an upper-case
/// character, and matches the whole set case-sensitively otherwise
/// (grep.rs, `multi_grep_search`). One capital would therefore change how
/// every other pattern matches, so the patterns are split into two groups
/// whose case decision is the same as each member's own:
///
/// - Lower-case group, matched with ASCII case folding. It holds the literal
///   query when it has no upper-case character, every alias with its ASCII
///   letters lower-cased when that leaves no capital, and the Unicode
///   lower-case form of every other alias. Non-ASCII letters in this group
///   match only as written, so `école` does not match `ÉCOLE`.
/// - Upper-case group, matched case-sensitively. It holds the literal query
///   verbatim when it has an upper-case character, and verbatim every alias
///   with a non-ASCII capital.
///
/// An upper-case pattern whose ASCII-folded form is in the lower-case group is
/// dropped, since the folded form already matches every occurrence of it.
///
/// The literal query (trimmed, without fff constraint parsing) is thus
/// matched at least as widely as the plain smart-case path matches the same
/// text, ASCII-foldable aliases match in any ASCII case, and an alias with a
/// non-ASCII capital matches at least verbatim. The group holding the literal
/// query comes first; empty groups are omitted.
#[cfg(any(feature = "code-search", test))]
fn alias_grep_patterns(query: &str, aliases: &[String]) -> Vec<Vec<String>> {
    let has_capital = |pattern: &str| pattern.chars().any(char::is_uppercase);
    let mut lower = Vec::new();
    let mut upper = Vec::new();
    let literal = query.trim();
    let literal_is_upper = has_capital(literal);
    if !literal.is_empty() {
        if literal_is_upper {
            upper.push(literal.to_owned());
        } else {
            lower.push(literal.to_owned());
        }
    }
    for alias in aliases.iter().filter(|alias| !alias.trim().is_empty()) {
        let folded = alias.to_ascii_lowercase();
        if !has_capital(&folded) {
            lower.push(folded);
            continue;
        }
        upper.push(alias.clone());
        let unicode_lower = alias.to_lowercase();
        if !has_capital(&unicode_lower) {
            lower.push(unicode_lower);
        }
    }
    // A case-sensitive pattern whose ASCII-folded form is already in the
    // folded group adds no hits, so drop it and save a pass over the files.
    upper.retain(|pattern| !lower.contains(&pattern.to_ascii_lowercase()));
    let mut groups = if literal_is_upper {
        vec![upper, lower]
    } else {
        vec![lower, upper]
    };
    groups.retain_mut(|group| {
        group.sort();
        group.dedup();
        !group.is_empty()
    });
    groups
}

/// Apply KG boost to a batch of chunks and sort by boosted score (descending).
/// Mutates `relevance_score` in place so downstream consumers can see the boost reflected
/// in the JSON output -- otherwise the ordering would be inexplicable.
///
/// The boosted score adds, in decreasing order of weight (#555):
/// - a bonus for the own file of a matched concept (`concept_files`), larger
///   than the other two terms combined, so among chunks with equal base
///   scores (every `search` chunk starts at 1.0) the concept's definition
///   outranks files that only mention or link to it;
/// - the per-concept boost from [`score_kg_boost`];
/// - [`DEFINING_LINE_BONUS`] when a concept matches on a heading or
///   `synonyms::` line.
///
/// Equal scores then order by source path and start line, so the result does
/// not depend on retrieval order. With no concepts the chunks keep their base
/// scores and retrieval order.
pub fn boost_chunks_with_kg(
    mut chunks: Vec<RetrievedChunk>,
    concepts: &[KgConcept],
    concept_files: &ConceptFiles,
) -> Vec<RetrievedChunk> {
    if concepts.is_empty() {
        chunks.sort_by(|a, b| b.relevance_score.total_cmp(&a.relevance_score));
        return chunks;
    }
    for chunk in chunks.iter_mut() {
        chunk.relevance_score += kg_boost(chunk, concepts, concept_files, None);
    }
    chunks.sort_by(by_relevance_then_place);
    chunks
}

/// The whole KG boost of one chunk; see [`boost_chunks_with_kg`]. `canonical` is
/// the canonical phrase of a query that is an exact thesaurus term (#685).
fn kg_boost(
    chunk: &RetrievedChunk,
    concepts: &[KgConcept],
    concept_files: &ConceptFiles,
    canonical: Option<&str>,
) -> f64 {
    if concepts.is_empty() && canonical.is_none() {
        return 0.0;
    }
    let weight = DEFAULT_KG_BOOST_WEIGHT;
    // Each tier dominates all lower tiers combined. Keep the concept's
    // own file first (#555), then prefer whole canonical content over
    // alias-only headings or matches in the file name (#685).
    let phrase_bonus = weight * concepts.len() as f64 + DEFINING_LINE_BONUS + 1.0;
    let own_file_bonus = if canonical.is_some() {
        2.0 * phrase_bonus
    } else {
        phrase_bonus
    };
    let mut boost = score_kg_boost(chunk, concepts, weight);
    if matches_on_defining_line(chunk, concepts) {
        boost += DEFINING_LINE_BONUS;
    }
    if canonical.is_some_and(|phrase| automata_concept_matches(&chunk.content, phrase)) {
        boost += phrase_bonus;
    }
    if concept_files.contains_source(&chunk.source) {
        boost += own_file_bonus;
    }
    boost
}

/// Only a single mixed identifier requests a record. Leave free text,
/// numeric queries and search operators to the normal ranker.
fn record_identifier(query: &str) -> Option<String> {
    let id = query.trim();
    (id.chars().all(char::is_alphanumeric)
        && id.chars().any(char::is_alphabetic)
        && id.bytes().any(|b| b.is_ascii_digit()))
    .then(|| id.to_lowercase())
}

/// Prefer an explicit revision attached to this identifier on this line.
/// The amendment label distinguishes a source row from a mention of the
/// same revision. Neither cue proves the record is authoritative.
fn record_revision(content: &str, id: &str) -> Option<(u64, bool)> {
    let text = content.to_lowercase();
    let mut best = None;
    for line in text.lines() {
        for (offset, _) in line.match_indices(id) {
            let prefix = &line[..offset];
            if prefix.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-') {
                continue;
            }
            let rest = &line[offset + id.len()..];
            if !rest.starts_with(',') && !rest.starts_with(char::is_whitespace) {
                continue;
            }
            let mut words = rest.strip_prefix(',').unwrap_or(rest).split_whitespace();
            if !matches!(words.next(), Some("revision" | "rev" | "rev." | "version")) {
                continue;
            }
            let Some(number) = words.next() else { continue };
            let digits = number
                .trim_end_matches(|c: char| c.is_ascii_punctuation() && !matches!(c, '-' | '_'));
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(n) = digits.parse::<u64>() else {
                continue;
            };
            let heading = prefix
                .trim_end()
                .trim_end_matches('|')
                .trim_end()
                .rsplit(['|', '.', '?', '!', ';'])
                .next()
                .unwrap_or_default();
            let amendment = heading
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| w == "amendment");
            best = best.max(Some((n, amendment)));
        }
    }
    best
}

/// Orders neighbouring items of equal score by revision, highest first. Items
/// with the same revision keep their order. `chunk` gives the chunk of an item.
fn break_record_ties<T>(items: &mut [T], id: &str, chunk: impl Fn(&T) -> &RetrievedChunk) {
    let score = |item: &T| chunk(item).relevance_score;
    for tied in items.chunk_by_mut(|a, b| score(a).total_cmp(&score(b)).is_eq()) {
        tied.sort_by_cached_key(|item| {
            std::cmp::Reverse(record_revision(&chunk(item).content, id))
        });
    }
}

/// fff-search 0.11.0 `FRESH_MMAP_THRESHOLD` (`src/constants.rs`) at its Linux
/// value. On a cache miss, `FileItem::get_content_for_search` (`src/types.rs`)
/// reads a file at or over that size through a fresh `memmap2::Mmap` that no
/// cache budget can refuse, and a concurrent truncation of the file then
/// raises SIGBUS. Upstream uses 1 MiB on macOS and 256 KiB on other Unix
/// targets; the 256 KiB value is used on every platform so one bound holds
/// everywhere. Upstream report: <https://github.com/dmtrKovalenko/fff/issues/926>.
#[cfg(feature = "code-search")]
const FRESH_MMAP_THRESHOLD_LINUX: u64 = 256 * 1024;

/// Upper bound on the size of a file `search_code` will read: one byte under
/// [`FRESH_MMAP_THRESHOLD_LINUX`]. fff-search skips a file when `size >
/// max_file_size` (in its prefilter and again before the mmap), so no file it
/// would map is ever read; such files are reported in
/// `HybridResults::skipped_files` instead.
///
/// Shared between the content-cache budget and `GrepSearchOptions` so the two
/// cannot drift apart: a file large enough to be refused by one but not the
/// other would be a silent inconsistency.
#[cfg(feature = "code-search")]
const MAX_GREP_FILE_SIZE: u64 = FRESH_MMAP_THRESHOLD_LINUX - 1;

/// The content of a searched file. The size limit applies here too, because the
/// file can have grown since it was listed.
#[cfg(feature = "code-search")]
pub(crate) fn read_searched_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    crate::collector::read_up_to(path, MAX_GREP_FILE_SIZE)
}

/// Whether the content of a listed file is searched, if the haystack has it.
#[cfg(feature = "code-search")]
fn is_searchable(file: &ListedFile) -> bool {
    !file.is_binary
        && (1..=MAX_GREP_FILE_SIZE).contains(&file.size)
        && !is_lockfile_path(&file.relative)
}

/// The text files in `haystack` that `MAX_GREP_FILE_SIZE` kept out of the
/// search, relative to the search root and in the order of `files`. Binary
/// files are never searched whatever their size and are not listed.
#[cfg(feature = "code-search")]
fn skipped_by_size(files: &[ListedFile], haystack: Haystack) -> Vec<String> {
    files
        .iter()
        .filter(|file| !file.is_binary && file.size > MAX_GREP_FILE_SIZE)
        .map(|file| &file.relative)
        .filter(|path| path_matches_haystack(haystack, path))
        .cloned()
        .collect()
}

/// A content-cache budget that refuses fff-search's mmap content cache outright.
///
/// fff-search maps file content through `memmap2::Mmap::map` (the crate's only
/// such call, in `get_cached_content`), whose safety contract requires that the
/// mapped file is not modified concurrently. The crate delegates that guarantee
/// to a background watcher, but `FilePicker::new` never installs one, so a
/// concurrent writer yields invalid-UTF-8 match text and an in-place truncation
/// raises SIGBUS. `max_files: 0` makes `get_cached_content` return `None` at its
/// count guard before it reaches `absolute_path` or `Mmap::map`, so every read
/// takes the slow path and lands in an owned buffer that no other process can
/// mutate. On Windows `get_cached_content` is already a stub returning `None`,
/// so this simply makes Unix behave the same way. See UF-039 / #293.
///
/// `max_file_size` must stay non-zero. It also gates the *slow* path
/// (`get_content_for_search` rejects any file whose `size > max_file_size`), so
/// zeroing it -- or using `ContentCacheBudget::zero()` -- would silence grep
/// entirely rather than harden it: zero matches, looking like a working fix.
/// `ContentCacheBudget::from_overrides` cannot express this budget either, as it
/// reads `max_files: 0` as "use the library default", hence the struct literal.
///
/// Scope: this removes *fff-search's* mapping, not all mapping in the process.
/// `FrecencyTracker::open` still memory-maps an LMDB data file and libgit2 maps
/// pack files; neither is covered here.
#[cfg(feature = "code-search")]
pub(crate) fn no_mmap_budget() -> fff_search::ContentCacheBudget {
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    fff_search::ContentCacheBudget {
        max_files: 0,
        max_bytes: 0,
        max_file_size: MAX_GREP_FILE_SIZE,
        cached_count: AtomicUsize::new(0),
        cached_bytes: AtomicU64::new(0),
    }
}

/// Extensions that belong to the `code` haystack. Deliberately an allowlist:
/// `--haystack code` must not degrade into "every file fff-search indexed",
/// which is what returned `Cargo.lock` and Markdown above Rust source (#404).
#[cfg(feature = "code-search")]
const CODE_EXTENSIONS: &[&str] = &[
    "rs", "py", "pyi", "js", "jsx", "mjs", "cjs", "ts", "tsx", "go", "java", "kt", "kts", "c", "h",
    "cc", "cpp", "cxx", "hpp", "hh", "cs", "rb", "php", "swift", "m", "mm", "scala", "sh", "bash",
    "zsh", "fish", "ps1", "sql", "lua", "pl", "pm", "r", "ex", "exs", "erl", "hrl", "hs", "ml",
    "mli", "clj", "cljs", "vue", "svelte", "zig", "nim", "dart", "groovy", "tf",
];

/// Extensions that belong to the `docs` haystack.
const DOC_EXTENSIONS: &[&str] = &[
    "md", "markdown", "mdx", "rst", "adoc", "asciidoc", "txt", "org",
];

/// Dependency lockfiles are never evidence: exclude them from every haystack
/// unless a future flag asks for them explicitly (#404).
#[cfg(feature = "code-search")]
const LOCKFILE_GLOBS: &[&str] = &[
    "**/Cargo.lock",
    "**/package-lock.json",
    "**/npm-shrinkwrap.json",
    "**/yarn.lock",
    "**/pnpm-lock.yaml",
    "**/bun.lockb",
    "**/poetry.lock",
    "**/Pipfile.lock",
    "**/Gemfile.lock",
    "**/composer.lock",
    "**/flake.lock",
    "**/go.sum",
];

/// File-name extension, lowercased. `None` for dotfiles and extensionless names.
fn extension_lowercase(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// True when a path is documentation rather than source, for the `all` haystack.
fn is_doc_path(path: &str) -> bool {
    extension_lowercase(path).is_some_and(|ext| DOC_EXTENSIONS.contains(&ext.as_str()))
}

#[cfg(feature = "code-search")]
pub(crate) fn is_lockfile_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.to_ascii_lowercase().ends_with(".lock") {
        return true;
    }
    LOCKFILE_GLOBS
        .iter()
        .filter_map(|glob| glob.strip_prefix("**/"))
        .any(|lock| lock.eq_ignore_ascii_case(name))
}

/// fff-search constraints for a haystack. Positive `Extension` constraints are
/// ORed by fff-search; everything else is ANDed, which is exactly the shape of
/// "source extensions, minus lockfiles".
#[cfg(feature = "code-search")]
pub(crate) fn haystack_constraints(haystack: Haystack) -> Vec<fff_search::Constraint<'static>> {
    use fff_search::Constraint;

    let mut constraints: Vec<Constraint<'static>> = Vec::new();
    match haystack {
        Haystack::Code => {
            constraints.extend(CODE_EXTENSIONS.iter().map(|ext| Constraint::Extension(ext)))
        }
        Haystack::Docs => {
            constraints.extend(DOC_EXTENSIONS.iter().map(|ext| Constraint::Extension(ext)))
        }
        Haystack::All => {}
    }

    constraints.push(Constraint::Not(Box::new(Constraint::Extension("lock"))));
    constraints.extend(
        LOCKFILE_GLOBS
            .iter()
            .map(|glob| Constraint::Not(Box::new(Constraint::Glob(glob)))),
    );
    constraints
}

#[cfg(feature = "code-search")]
fn path_matches_haystack(haystack: Haystack, path: &str) -> bool {
    if is_lockfile_path(path) {
        return false;
    }
    match haystack {
        Haystack::Code => extension_lowercase(path)
            .is_some_and(|extension| CODE_EXTENSIONS.contains(&extension.as_str())),
        Haystack::Docs => extension_lowercase(path)
            .is_some_and(|extension| DOC_EXTENSIONS.contains(&extension.as_str())),
        Haystack::All => true,
    }
}

/// The `haystack` label a result carries in JSON output and in the sufficiency
/// judge's diversity count.
#[cfg(feature = "code-search")]
pub(crate) fn chunk_haystack(haystack: Haystack, path: &str) -> &'static str {
    match haystack {
        Haystack::Code => "code",
        Haystack::Docs => "docs",
        Haystack::All if is_doc_path(path) => "docs",
        Haystack::All => "code",
    }
}

/// A file whose name matched a `--files` pattern. Paths are absolute so callers
/// can open them without knowing which `--paths` root produced them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileMatch {
    pub path: String,
    pub score: i32,
}

/// Search file *names* under `paths`, ranked by fff-search's fuzzy matcher (#472).
///
/// This is the filename half of a file lookup: no file content is read and no
/// chunk machinery runs. Query filters parse the same way as the interactive
/// picker, so `tgp` matches `terraphim-grep.js`. Results are absolute paths,
/// sorted by descending match score, then by path, and truncated to `limit`
/// overall. The git state does not change the order (#678). It is read only
/// for a pattern that filters by it, such as `git:modified`.
pub async fn search_file_names(
    pattern: &str,
    paths: &[PathBuf],
    limit: usize,
) -> Result<Vec<FileMatch>, String> {
    #[cfg(feature = "code-search")]
    {
        use fff_search::{FilePicker, FuzzySearchOptions, PaginationArgs, QueryParser};

        let query = QueryParser::default().parse(pattern);
        let mut matches: Vec<FileMatch> = Vec::new();

        for root in paths {
            // Absolute roots make the returned paths directly usable and keep
            // `.` from leaking into every result.
            let root = std::fs::canonicalize(root)
                .map_err(|e| format!("Cannot resolve search path {}: {e}", root.display()))?;
            let root = CheckedRoot::folder(&root)?;

            let mut add_matches = |picker: &FilePicker| {
                let found = picker.fuzzy_search(
                    &query,
                    None,
                    FuzzySearchOptions {
                        max_threads: 0,
                        current_file: None,
                        // The limit is applied once, over the pooled results of
                        // all roots. A per-root cap would make the result set
                        // the per-root top-N rather than the global top-N, so a
                        // root that sorts lower would be missing from the
                        // results entirely (terraphim-clients#515). `limit: 0`
                        // means "no pagination" to fff-search.
                        pagination: PaginationArgs {
                            offset: 0,
                            limit: 0,
                        },
                        ..FuzzySearchOptions::default()
                    },
                );
                for (item, score) in found.items.iter().zip(found.scores.iter()) {
                    matches.push(FileMatch {
                        path: item
                            .absolute_path(picker, root.path())
                            .to_string_lossy()
                            .to_string(),
                        score: score.total - score.git_status_boost - score.git_recency_boost,
                    });
                }
            };

            // Made before the walk, so a root that fff-search refuses is not
            // walked first.
            let mut picker = empty_picker(&root)?;
            if query.constraints.iter().any(needs_git_status) {
                picker
                    .collect_files()
                    .map_err(|e| format!("File scan failed: {e}"))?;
                add_matches(&picker);
            } else {
                for files in list_files(root.path()).chunks(PICKER_CAPACITY) {
                    add_matches(&picker_over(&root, files)?);
                }
            }
        }

        matches.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
        // Overlapping roots can yield the same file twice, and the contract is
        // one path per line (terraphim-clients#515). The first occurrence is
        // kept, and the sort puts the highest-scoring copy first.
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        matches.retain(|entry| seen.insert(entry.path.clone()));
        matches.truncate(limit);
        Ok(matches)
    }

    #[cfg(not(feature = "code-search"))]
    {
        let _ = (pattern, paths, limit);
        Err(
            "terraphim-grep was built without the `code-search` feature; filename search \
             requires it. Rebuild with `--features code-search` (the default)."
                .to_string(),
        )
    }
}

/// Whether evaluating `constraint` needs the git status of the files. Only file
/// name queries can have such a constraint: `parse_grep_query` reads `git:` as
/// text.
#[cfg(feature = "code-search")]
fn needs_git_status(constraint: &fff_search::Constraint<'_>) -> bool {
    match constraint {
        fff_search::Constraint::GitStatus(_) => true,
        fff_search::Constraint::Not(inner) => needs_git_status(inner),
        _ => false,
    }
}

/// Files searched in one step. A search stops after the steps in which it finds
/// more matching lines than it may return. A larger step counts larger folders
/// exactly, a smaller one stops sooner and holds fewer matches in memory.
#[cfg(feature = "code-search")]
const FILES_PER_STEP: usize = 512;

/// A search starts with one step and doubles the number it runs at once up to
/// this one: a common word stops it early, a rare one does not make it wait for
/// each step in turn. It is a constant, not the number of processors, so the
/// reported number of matching lines is the same on every host.
#[cfg(feature = "code-search")]
const MAX_STEPS_AT_ONCE: usize = 16;

#[cfg(feature = "code-search")]
const _: () = assert!(FILES_PER_STEP <= PICKER_CAPACITY);

pub struct HybridSearcher {
    role_graph: Arc<tokio::sync::RwLock<terraphim_rolegraph::RoleGraph>>,
    /// Kept alongside the rolegraph so KG-style boosting still works when no documents
    /// have been indexed into the graph. The rolegraph requires indexed documents to
    /// return meaningful query results; the raw thesaurus is enough to identify which
    /// of the user's known concepts touch the query.
    thesaurus: terraphim_types::Thesaurus,
    search_paths: Vec<PathBuf>,
}

impl HybridSearcher {
    pub fn new(
        role_name: String,
        thesaurus: terraphim_types::Thesaurus,
    ) -> Result<Self, terraphim_rolegraph::Error> {
        let rolegraph = terraphim_rolegraph::RoleGraph::new_sync(
            terraphim_types::RoleName::new(&role_name),
            thesaurus.clone(),
        )?;

        Ok(Self {
            role_graph: Arc::new(tokio::sync::RwLock::new(rolegraph)),
            thesaurus,
            search_paths: vec![PathBuf::from(".")],
        })
    }

    pub fn with_search_path(mut self, path: PathBuf) -> Self {
        self.search_paths = vec![path];
        self
    }

    pub fn with_search_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.search_paths = paths;
        self
    }

    /// Full exact membership used by retrieval and sufficiency, not presentation.
    pub(crate) fn exact_query_aliases(&self, query: &str) -> Vec<String> {
        exact_query_aliases(query, &self.thesaurus)
    }

    pub async fn search(
        &self,
        query: &str,
        options: &GrepOptions,
    ) -> Result<HybridResults, String> {
        Ok(self.search_phrase(query, options).await?.results)
    }

    /// Like [`HybridSearcher::search`], and also reports whether matching lines
    /// were left out, and which files were searched.
    pub(crate) async fn search_phrase(
        &self,
        query: &str,
        options: &GrepOptions,
    ) -> Result<PhraseSearch, String> {
        let max_results = options.max_results;
        let search_paths = self.search_paths.clone();
        let role_graph = self.role_graph.clone();
        let query_owned = query.to_string();

        let thesaurus = self.thesaurus.clone();

        // Rank with every matched concept, but report only `max_results` of
        // them, as before: the list is a prefix of the same ordering.
        let ranking_concepts = Self::search_kg(
            &query_owned,
            KG_RANKING_CONCEPT_LIMIT.max(max_results),
            role_graph.clone(),
            &thesaurus,
        )
        .await?;
        let kg_concepts: Vec<KgConcept> =
            ranking_concepts.iter().take(max_results).cloned().collect();
        let concept_files = ConceptFiles::from_concepts(&ranking_concepts, &thesaurus);
        let canonical = exact_term(&query_owned, &thesaurus)
            .map(|term| term.value.as_str().trim())
            .filter(|phrase| !phrase.is_empty());
        let record = record_identifier(query);
        let candidate_limit =
            if ranking_concepts.is_empty() && canonical.is_none() && record.is_none() {
                max_results
            } else {
                KG_CANDIDATE_LIMIT.max(max_results)
            };
        let aliases = exact_query_aliases(&query_owned, &thesaurus);
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut skipped_files = Vec::new();
        let mut truncation = SearchTruncation::default();
        #[cfg(feature = "code-search")]
        let mut searched = Vec::new();
        for path in search_paths.iter() {
            let found = Self::search_code(
                &query_owned,
                &aliases,
                candidate_limit,
                options.context_lines,
                path.clone(),
                options.haystack,
            )
            .await?;
            candidates.extend(found.candidates);
            skipped_files.extend(found.skipped_files);
            truncation.matches_found += found.matches_found;
            truncation.matches_found_is_lower_bound |= found.is_lower_bound;
            #[cfg(feature = "code-search")]
            searched.extend(found.searched);
        }

        // Boost KG matches above generic matches; the boosted score is what the
        // JSON output reports so downstream tools see why a chunk ranked where
        // it did. Truncate to max_results AFTER boosting so the KG-ranked tail
        // survives the candidate cut. The limit is shared across haystacks so
        // `all` cannot return twice the caller asked for.
        for (chunk, _) in &mut candidates {
            chunk.relevance_score += kg_boost(chunk, &ranking_concepts, &concept_files, canonical);
        }
        candidates.sort_by(|(a, _), (b, _)| by_relevance_then_place(a, b));
        if let Some(id) = record {
            break_record_ties(&mut candidates, &id, |(chunk, _)| chunk);
        }
        candidates.truncate(max_results);
        truncation.matches_returned = candidates.iter().map(|(_, lines)| lines).sum();
        truncation.truncated = truncation.matches_returned < truncation.matches_found;
        let selected: Vec<RetrievedChunk> =
            candidates.into_iter().map(|(chunk, _)| chunk).collect();

        let (code_results, doc_results) = match options.haystack {
            Haystack::Code => (selected, vec![]),
            Haystack::Docs => (vec![], selected),
            Haystack::All => selected
                .into_iter()
                .partition(|chunk| chunk.haystack == "code"),
        };

        let results = HybridResults {
            code_results,
            doc_results,
            kg_concepts,
            skipped_files,
        };
        Ok(PhraseSearch {
            results,
            truncation,
            #[cfg(feature = "code-search")]
            searched,
        })
    }

    async fn search_kg(
        query: &str,
        limit: usize,
        graph: Arc<tokio::sync::RwLock<terraphim_rolegraph::RoleGraph>>,
        thesaurus: &terraphim_types::Thesaurus,
    ) -> Result<Vec<KgConcept>, String> {
        let graph_guard = graph.read().await;

        let matches = graph_guard
            .query_graph_with_trigger_fallback(query, None, Some(limit), false)
            .map_err(|e| e.to_string())?;

        if !matches.is_empty() {
            let concepts = matches
                .into_iter()
                .map(|(doc_id, indexed_doc)| KgConcept {
                    id: 0,
                    name: doc_id,
                    display_value: None,
                    score: indexed_doc.rank as f64,
                })
                .collect();
            return Ok(concepts);
        }

        // Fallback: rolegraph returned nothing (graph has no indexed documents yet, or no
        // node matched the query). Fall back to thesaurus-only matching through
        // `terraphim_automata`, preserving the same Aho-Corasick semantics as the rest of
        // Terraphim rather than using ad-hoc substring matching.
        Ok(thesaurus_query_concepts(
            &query.to_lowercase(),
            thesaurus,
            limit,
        ))
    }

    async fn search_code(
        query: &str,
        aliases: &[String],
        limit: usize,
        context_lines: usize,
        search_path: PathBuf,
        haystack: Haystack,
    ) -> Result<RootMatches, String> {
        #[cfg(feature = "code-search")]
        {
            use fff_search::parse_grep_query;

            let metadata = std::fs::symlink_metadata(&search_path).map_err(|error| {
                format!(
                    "Cannot inspect search path {}: {error}",
                    search_path.display()
                )
            })?;
            if !metadata.is_file() && !metadata.is_dir() {
                return Err(format!(
                    "Search path must be a regular file or directory, not a symlink or special file: {}",
                    search_path.display()
                ));
            }
            let selected_file = if metadata.is_file() {
                Some(std::fs::canonicalize(&search_path).map_err(|error| {
                    format!(
                        "Cannot resolve search file {}: {error}",
                        search_path.display()
                    )
                })?)
            } else {
                None
            };
            let root = match &selected_file {
                Some(file) => CheckedRoot::parent_of_file(file)?,
                None => CheckedRoot::folder(&search_path)?,
            };

            // Made before the walk, so a root that fff-search refuses is not
            // walked first.
            let mut picker = empty_picker(&root)?;
            let base_path = picker.base_path().to_path_buf();
            let new_collector = || Collector {
                base: &base_path,
                haystack,
                context_lines,
                max_file_size: MAX_GREP_FILE_SIZE,
                limit,
                found: RootMatches::default(),
            };

            if let Some(file) = &selected_file {
                let mut collector = new_collector();
                picker
                    .add_new_file(file)
                    .ok_or_else(|| format!("Cannot index selected file: {}", file.display()))?;
                let source = file.file_name().unwrap_or_default().to_string_lossy();
                if !path_matches_haystack(haystack, &source) {
                    return Ok(RootMatches::default());
                }
                if aliases.is_empty() {
                    let mut fff_query = parse_grep_query(query);
                    if !fff_query.constraints.is_empty() {
                        let mut filter = fff_search::FFFQuery {
                            raw_query: "",
                            constraints: fff_query.constraints.clone(),
                            fuzzy_query: fff_search::FuzzyQuery::Empty,
                            location: None,
                        };
                        let mut matched = !picker
                            .fuzzy_search(&filter, None, fff_search::FuzzySearchOptions::default())
                            .items
                            .is_empty();
                        if !matched
                            && filter.constraints.iter().any(|constraint| {
                                matches!(constraint, fff_search::Constraint::FilePath(_))
                            })
                        {
                            filter.constraints.retain(|constraint| {
                                !matches!(constraint, fff_search::Constraint::FilePath(_))
                            });
                            matched = !picker
                                .fuzzy_search(
                                    &filter,
                                    None,
                                    fff_search::FuzzySearchOptions::default(),
                                )
                                .items
                                .is_empty();
                        }
                        if !matched {
                            return Ok(RootMatches::default());
                        }
                        fff_query.constraints.clear();
                    }
                    let result = picker.grep(&fff_query, &collector.grep_options());
                    collector.add_results(&picker, vec![result]);
                } else {
                    let groups = alias_grep_patterns(query, aliases);
                    collector.add_pattern_groups(&picker, &groups, &[]);
                }
                let mut files: Vec<ListedFile> = picker
                    .get_files()
                    .iter()
                    .map(|file| ListedFile {
                        relative: file.relative_path(&picker),
                        size: file.size,
                        is_binary: file.is_binary(),
                    })
                    .collect();
                let skipped_files = skipped_by_size(&files, haystack);
                files.retain(is_searchable);
                return Ok(RootMatches {
                    skipped_files,
                    searched: Some(SearchedRoot {
                        root,
                        // The file has passed the haystack above. A second look
                        // together with the filters of the query would let it
                        // pass a filter such as `*.md`: fff-search joins
                        // extensions with "or".
                        haystack: Haystack::All,
                        files,
                    }),
                    ..collector.found
                });
            }

            let parsed = parse_grep_query(query);
            let mut constraints: Vec<fff_search::Constraint<'_>> = haystack_constraints(haystack);
            constraints.extend(parsed.constraints.iter().cloned());
            let groups: Vec<Vec<String>> = if aliases.is_empty() {
                vec![vec![parsed.grep_text()]]
            } else {
                alias_grep_patterns(query, aliases)
            };
            if groups.iter().flatten().all(|p| p.is_empty()) {
                return Ok(RootMatches::default());
            }

            let mut files = list_files(&base_path);
            let skipped_files = skipped_by_size(&files, haystack);
            files.retain(is_searchable);
            let search_step = |step: &[ListedFile]| -> Result<RootMatches, String> {
                let picker = picker_over(&root, step)?;
                let mut collector = new_collector();
                collector.add_pattern_groups(&picker, &groups, &constraints);
                Ok(collector.found)
            };

            // The files are in path order, so the first `limit` chunks are the
            // ones to keep. The search goes on until it has seen one matching
            // line more than it may keep, or there are no more files: only then
            // is it known whether lines were left out.
            let mut found = RootMatches {
                skipped_files,
                ..RootMatches::default()
            };
            let mut steps: Vec<&[ListedFile]> = files.chunks(FILES_PER_STEP).collect();
            let mut steps_at_once = 1;
            while !steps.is_empty() {
                if found.leaves_lines_out() {
                    found.is_lower_bound = true;
                    break;
                }
                let rest = steps.split_off(steps_at_once.min(steps.len()));
                let results: Vec<_> = std::thread::scope(|scope| {
                    let searches: Vec<_> = steps
                        .iter()
                        .map(|step| scope.spawn(|| search_step(step)))
                        .collect();
                    searches.into_iter().map(|search| search.join()).collect()
                });
                for result in results {
                    let later = result.map_err(|_| "A search thread panicked".to_string())??;
                    found.append(later, limit);
                }
                steps = rest;
                steps_at_once = (steps_at_once * 2).min(MAX_STEPS_AT_ONCE);
            }
            found.searched = Some(SearchedRoot {
                root,
                haystack,
                files,
            });
            Ok(found)
        }

        #[cfg(not(feature = "code-search"))]
        {
            let _ = (query, aliases, limit, context_lines, search_path, haystack);
            // `code-search` is a default feature, so reaching here means the binary was
            // built with `--no-default-features` (or a custom set omitting it). Returning
            // an empty Vec silently makes every query look like "0 results" with no
            // explanation -- warn once so the cause is obvious rather than mysterious.
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    "terraphim-grep was built without the `code-search` feature; \
                     file-content search is disabled and every query returns no matches. \
                     Rebuild with `--features code-search` (the default) to enable grep."
                );
            });
            Ok(RootMatches::default())
        }
    }

    pub fn fuse_and_rank(&self, mut results: Vec<RetrievedChunk>) -> Vec<RetrievedChunk> {
        results.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_ties_preserve_stronger_scores_and_query_scope() {
        for term in ["", "2026", "notes", "X9 revision 7", "X9*"] {
            assert_eq!(record_identifier(term), None);
        }
        assert_eq!(record_identifier("Б5").as_deref(), Some("б5"));
        assert_eq!(record_revision("Б5, revision 4.", "б5"), Some((4, false)));
        assert_eq!(record_revision("X9\nrevision 2", "x9"), None);
        assert_eq!(record_revision("X9,rev. 2", "x9"), Some((2, false)));
        assert_eq!(record_revision("Y-X9 revision 7", "x9"), None);
        assert_eq!(record_revision("X9 rev +8", "x9"), None);
        assert_eq!(
            record_revision("An amendment. See X9 rev 2", "x9"),
            Some((2, false))
        );
        let mut chunks = ["X9 revision 1", "X9 revision 4", "X9 revision 8"].map(|body| {
            RetrievedChunk::from(Document {
                body: body.into(),
                ..Default::default()
            })
        });
        chunks[0].relevance_score = 2.0;
        break_record_ties(&mut chunks, "x9", |chunk| chunk);
        assert_eq!(chunks[0].content, "X9 revision 1");
        assert_eq!(chunks[1].content, "X9 revision 8");
    }

    #[tokio::test]
    async fn test_hybrid_results_empty() {
        let results = HybridResults {
            skipped_files: vec![],
            code_results: vec![],
            doc_results: vec![],
            kg_concepts: vec![],
        };
        assert!(results.is_empty());
        assert_eq!(results.total_results(), 0);
    }

    #[tokio::test]
    async fn test_hybrid_results_to_chunks() {
        let results = HybridResults {
            skipped_files: vec![],
            code_results: vec![RetrievedChunk {
                content: "test".to_string(),
                source: "file1.rs".to_string(),
                line_start: Some(1),
                line_end: Some(1),
                relevance_score: 0.9,
                haystack: "code",
            }],
            doc_results: vec![RetrievedChunk {
                content: "test doc".to_string(),
                source: "file2.md".to_string(),
                line_start: Some(5),
                line_end: Some(5),
                relevance_score: 0.8,
                haystack: "docs",
            }],
            kg_concepts: vec![],
        };

        let chunks = results.to_chunks();
        assert_eq!(chunks.len(), 2);
        assert_eq!(results.total_results(), 2);
    }

    /// Regression for #47: a default build (which now enables `code-search`) must grep
    /// file contents over a populated directory and return matches. Before the fix the
    /// `code-search` feature was off by default, so `search_code` compiled to a no-op stub
    /// and this exact scenario silently produced zero chunks.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn default_build_greps_populated_directory() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        std::fs::write(
            tmp.path().join("alpha.rs"),
            "fn configure_pipeline() { /* pipeline setup */ }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("beta.rs"),
            "fn run_pipeline() { configure_pipeline(); }\n",
        )
        .unwrap();

        let searcher = HybridSearcher::new(
            "test-role".to_string(),
            terraphim_types::Thesaurus::new("t".to_string()),
        )
        .expect("build hybrid searcher")
        .with_search_path(tmp.path().to_path_buf());

        let results = searcher
            .search(
                "pipeline",
                &GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed");

        assert!(
            !results.code_results.is_empty(),
            "default build must return file-content matches over {:?}, got none",
            tmp.path()
        );
    }

    /// A library caller gets the order by revision too (#685).
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn library_search_keeps_the_order_by_revision() {
        let dir = tempfile::tempdir().unwrap();
        for (file, revision) in [("a.md", 1), ("z.md", 4), ("b.rs", 3), ("y.rs", 5)] {
            std::fs::write(
                dir.path().join(file),
                format!("// ZX9 revision {revision}\n"),
            )
            .unwrap();
        }
        let searcher = HybridSearcher::new(
            "test-role".to_string(),
            terraphim_types::Thesaurus::new("t".to_string()),
        )
        .unwrap()
        .with_search_path(dir.path().to_path_buf());
        let sources = |chunks: Vec<RetrievedChunk>| -> Vec<String> {
            chunks.into_iter().map(|chunk| chunk.source).collect()
        };
        for (haystack, expected) in [
            (Haystack::Docs, vec!["z.md", "a.md"]),
            (Haystack::Code, vec!["y.rs", "b.rs"]),
        ] {
            let options = GrepOptions {
                haystack,
                ..Default::default()
            };
            let results = searcher.search("ZX9", &options).await.unwrap();
            assert_eq!(sources(results.to_chunks()), expected);
            assert_eq!(sources(results.to_chunks_for("ZX9")), expected);
        }
        let options = GrepOptions {
            haystack: Haystack::All,
            ..Default::default()
        };
        let results = searcher.search("ZX9", &options).await.unwrap();
        assert_eq!(
            sources(results.to_chunks()),
            ["y.rs", "b.rs", "z.md", "a.md"]
        );
        assert_eq!(
            sources(results.to_chunks_for("ZX9")),
            ["y.rs", "z.md", "b.rs", "a.md"]
        );
    }

    /// Multiple search paths must be scanned and their results merged.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn multiple_search_paths_merge_results() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir_a = tmp.path().join("a");
        let dir_b = tmp.path().join("b");
        std::fs::create_dir(&dir_a).unwrap();
        std::fs::create_dir(&dir_b).unwrap();
        std::fs::write(dir_a.join("alpha.rs"), "fn shared_term() {}\n").unwrap();
        std::fs::write(dir_b.join("beta.rs"), "fn shared_term() {}\n").unwrap();

        let searcher = HybridSearcher::new(
            "test-role".to_string(),
            terraphim_types::Thesaurus::new("t".to_string()),
        )
        .expect("build hybrid searcher")
        .with_search_paths(vec![dir_a.clone(), dir_b.clone()]);

        let results = searcher
            .search(
                "shared_term",
                &GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed");

        assert_eq!(
            results.code_results.len(),
            2,
            "expected one match from each of {:?} and {:?}",
            dir_a,
            dir_b
        );
    }

    /// #472: filename search ranks fuzzy matches and never reads content.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn file_name_search_ranks_fuzzy_matches() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("plugins")).unwrap();
        std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
        std::fs::write(tmp.path().join("plugins/terraphim-grep.js"), "x\n").unwrap();
        std::fs::write(tmp.path().join("plugins/other.js"), "y\n").unwrap();
        std::fs::write(tmp.path().join("docs/readme.md"), "z\n").unwrap();

        let matches = search_file_names("tgp", &[tmp.path().to_path_buf()], 10)
            .await
            .expect("filename search");

        assert!(!matches.is_empty(), "tgp must match a file name");
        assert!(
            matches[0].path.ends_with("terraphim-grep.js"),
            "fuzzy subsequence ranking should put the plugin first, got {:?}",
            matches.iter().map(|m| &m.path).collect::<Vec<_>>()
        );
        assert!(
            matches
                .iter()
                .all(|m| std::path::Path::new(&m.path).is_absolute()),
            "returned paths must be absolute"
        );

        let limited = search_file_names("js", &[tmp.path().to_path_buf()], 1)
            .await
            .expect("filename search");
        assert_eq!(limited.len(), 1, "limit must be honoured");

        let none = search_file_names("zzzz-not-a-file", &[tmp.path().to_path_buf()], 10)
            .await
            .expect("filename search");
        assert!(none.is_empty());
    }

    /// #404: `--haystack code` used to search every indexed file, so lockfiles and
    /// Markdown outranked Rust source; `--haystack docs` returned nothing at all.
    /// Fixture matches the issue's acceptance: `.rs`, `.md`, `Cargo.lock`, `.toml`.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn haystack_classifies_source_docs_and_lockfiles() {
        async fn run(searcher: &HybridSearcher, haystack: Haystack) -> HybridResults {
            searcher
                .search(
                    "haystack_marker",
                    &GrepOptions {
                        haystack,
                        max_results: 20,
                        ..GrepOptions::default()
                    },
                )
                .await
                .expect("search should succeed")
        }

        let tmp = tempfile::TempDir::new().expect("tempdir");
        std::fs::write(
            tmp.path().join("alpha.rs"),
            "fn haystack_marker() { /* source */ }\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("notes.md"), "haystack_marker in prose\n").unwrap();
        std::fs::write(tmp.path().join("Cargo.lock"), "# haystack_marker\n").unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "haystack_marker = \"1\"\n").unwrap();

        let searcher = HybridSearcher::new(
            "test-role".to_string(),
            terraphim_types::Thesaurus::new("t".to_string()),
        )
        .expect("build hybrid searcher")
        .with_search_path(tmp.path().to_path_buf());

        let code = run(&searcher, Haystack::Code).await;
        let code_sources: Vec<&str> = code
            .code_results
            .iter()
            .map(|chunk| chunk.source.as_str())
            .collect();
        assert_eq!(
            code_sources,
            vec!["alpha.rs"],
            "--haystack code must return source files only, got {code_sources:?}"
        );
        assert!(code.doc_results.is_empty());
        assert!(code.code_results.iter().all(|c| c.haystack == "code"));

        let docs = run(&searcher, Haystack::Docs).await;
        let doc_sources: Vec<&str> = docs
            .doc_results
            .iter()
            .map(|chunk| chunk.source.as_str())
            .collect();
        assert_eq!(
            doc_sources,
            vec!["notes.md"],
            "--haystack docs must return the Markdown, got {doc_sources:?}"
        );
        assert!(docs.code_results.is_empty());
        assert!(docs.doc_results.iter().all(|c| c.haystack == "docs"));

        let all = run(&searcher, Haystack::All).await;
        let mut all_sources: Vec<&str> = all
            .code_results
            .iter()
            .chain(all.doc_results.iter())
            .map(|chunk| chunk.source.as_str())
            .collect();
        all_sources.sort_unstable();
        assert!(
            all_sources.contains(&"alpha.rs") && all_sources.contains(&"notes.md"),
            "--haystack all must return both source and docs, got {all_sources:?}"
        );
        assert!(
            !all_sources.contains(&"Cargo.lock"),
            "lockfiles must be excluded from every haystack, got {all_sources:?}"
        );
        assert!(
            all.code_results.iter().all(|c| c.haystack == "code"),
            "source chunks must be labelled code in the all haystack"
        );
        assert!(
            all.doc_results.iter().all(|c| c.haystack == "docs"),
            "Markdown chunks must be labelled docs in the all haystack"
        );
    }

    fn chunk(source: &str, content: &str, score: f64) -> RetrievedChunk {
        RetrievedChunk {
            content: content.to_string(),
            source: source.to_string(),
            line_start: Some(1),
            line_end: Some(1),
            relevance_score: score,
            haystack: "code",
        }
    }

    fn concept(name: &str, score: f64) -> KgConcept {
        KgConcept {
            id: 0,
            name: name.to_string(),
            display_value: None,
            score,
        }
    }

    fn test_thesaurus(terms: &[&str]) -> terraphim_types::Thesaurus {
        let mut thesaurus = terraphim_types::Thesaurus::new("test".to_string());
        for (idx, term) in terms.iter().enumerate() {
            let key = terraphim_types::NormalizedTermValue::from(*term);
            let normalised = terraphim_types::NormalizedTerm::new(idx as u64, key.clone());
            thesaurus.insert(key, normalised);
        }
        thesaurus
    }

    #[test]
    fn thesaurus_query_concepts_uses_automata_not_substring_expansion() {
        let thesaurus = test_thesaurus(&["auth", "authorisation", "authentication"]);

        let concepts = thesaurus_query_concepts("auth", &thesaurus, 10);

        assert_eq!(concepts.len(), 1);
        assert_eq!(concepts[0].name, "auth");
    }

    #[test]
    fn thesaurus_query_concepts_expands_shared_normalised_term() {
        let mut thesaurus = terraphim_types::Thesaurus::new("test".to_string());
        let normalised = terraphim_types::NormalizedTermValue::from("auth");
        for (idx, term) in ["auth", "authentication", "authorisation"]
            .iter()
            .enumerate()
        {
            let key = terraphim_types::NormalizedTermValue::from(*term);
            thesaurus.insert(
                key,
                terraphim_types::NormalizedTerm::new(idx as u64, normalised.clone()),
            );
        }

        let concepts = thesaurus_query_concepts("auth", &thesaurus, 10);
        let names = concepts
            .into_iter()
            .map(|concept| concept.name)
            .collect::<Vec<_>>();

        assert_eq!(names, vec!["auth", "authentication", "authorisation"]);
    }

    #[test]
    fn retrieval_preserves_compound_and_unknown_queries() {
        let thesaurus = test_thesaurus(&["auth", "authorisation"]);
        assert_eq!(
            exact_query_aliases("auth AND deployment", &thesaurus),
            Vec::<String>::new()
        );
        assert!(exact_query_aliases("author", &thesaurus).is_empty());
        assert!(exact_query_aliases("unknown", &thesaurus).is_empty());
    }

    #[test]
    fn alias_patterns_fold_aliases_and_keep_a_capitalised_literal_verbatim() {
        let aliases = vec!["syse.24".to_string(), "SYSE.24 Example".to_string()];
        assert_eq!(
            alias_grep_patterns(" SYSE.24 ", &aliases),
            vec![vec!["syse.24", "syse.24 example"]]
        );
        assert_eq!(
            alias_grep_patterns("SYSE.24", &["SYSE.24 Example".to_string()]),
            vec![vec!["SYSE.24"], vec!["syse.24 example"]]
        );
        assert_eq!(
            alias_grep_patterns("judgment", &["Decision".to_string()]),
            vec![vec!["decision", "judgment"]]
        );
    }

    #[test]
    fn alias_patterns_isolate_non_ascii_capitals_from_the_folded_group() {
        let aliases = vec![
            "school".to_string(),
            "école".to_string(),
            "École".to_string(),
        ];
        assert_eq!(
            alias_grep_patterns("school", &aliases),
            vec![vec!["school", "école"], vec!["École"]]
        );
        let aliases = vec!["école".to_string(), "École Normale".to_string()];
        assert_eq!(
            alias_grep_patterns("École", &aliases),
            vec![
                vec!["École", "École Normale"],
                vec!["école", "école normale"]
            ]
        );
        assert!(alias_grep_patterns(" ", &[" ".to_string()]).is_empty());
    }

    #[test]
    fn kg_boost_promotes_matching_chunks_to_top() {
        // Two chunks with identical base scores. Only one mentions the KG concept in its
        // path or content. After boost, the matching chunk must rank first -- this is the
        // "your knowledge tops the results" guarantee.
        let chunks = vec![
            chunk("src/parse_csv.rs", "fn parse_csv() {}", 1.0),
            chunk("src/retry_policy.rs", "pub struct RetryPolicy {}", 1.0),
        ];
        let concepts = vec![concept("retry_policy", 0.9)];

        let ranked = boost_chunks_with_kg(chunks, &concepts, &ConceptFiles::default());
        assert_eq!(ranked[0].source, "src/retry_policy.rs");
        assert!(
            ranked[0].relevance_score > ranked[1].relevance_score,
            "KG-matched chunk must outscore the unmatched chunk: {:?} vs {:?}",
            ranked[0].relevance_score,
            ranked[1].relevance_score,
        );
    }

    #[test]
    fn kg_boost_no_concepts_is_a_noop() {
        // No KG concepts -> no boost -> ordering by base score only. Confirms the boost
        // path stays neutral when there's nothing to learn from the KG.
        let chunks = vec![chunk("a.rs", "alpha", 0.5), chunk("b.rs", "beta", 0.9)];
        let ranked = boost_chunks_with_kg(chunks, &[], &ConceptFiles::default());
        assert_eq!(ranked[0].source, "b.rs");
        assert!((ranked[0].relevance_score - 0.9).abs() < f64::EPSILON);
    }

    #[test]
    fn kg_boost_stacks_when_multiple_concepts_match() {
        // A chunk that matches *two* concepts gets a larger boost than one matching only
        // one. Pins down the additive behaviour of score_kg_boost.
        let one_match = chunk("src/retry.rs", "fn retry() {}", 1.0);
        let two_matches = chunk("src/retry.rs", "fn retry() -> backoff::Result<()>", 1.0);
        let concepts = vec![concept("retry", 1.0), concept("backoff", 1.0)];

        let b1 = score_kg_boost(&one_match, &concepts, 1.0);
        let b2 = score_kg_boost(&two_matches, &concepts, 1.0);
        assert!(
            b2 > b1,
            "two-concept match must score higher than one-concept match: {b2} vs {b1}"
        );
    }

    #[test]
    fn kg_boost_does_not_match_concept_embedded_in_larger_word() {
        let author_only = chunk("docs/plan.md", "**Author**: OpenCode", 1.0);
        let concepts = vec![concept("auth", 1.0)];

        let boost = score_kg_boost(&author_only, &concepts, 1.0);

        assert_eq!(boost, 0.0, "auth must not match Author");
    }

    #[test]
    fn kg_boost_matches_concept_at_identifier_boundary() {
        let auth_identifier = chunk("src/auth_middleware.rs", "fn auth_middleware() {}", 1.0);
        let concepts = vec![concept("auth", 1.0)];

        let boost = score_kg_boost(&auth_identifier, &concepts, 1.0);

        assert!(boost > 0.0, "auth should match auth_middleware");
    }

    #[test]
    fn kg_boost_keeps_author_only_chunk_below_real_auth_chunk() {
        let chunks = vec![
            chunk("docs/design.md", "**Author**: OpenCode", 1.0),
            chunk("src/auth_middleware.rs", "fn auth_middleware() {}", 1.0),
        ];
        let concepts = vec![concept("auth", 1.0)];

        let ranked = boost_chunks_with_kg(chunks, &concepts, &ConceptFiles::default());

        assert_eq!(ranked[0].source, "src/auth_middleware.rs");
        assert_eq!(ranked[1].source, "docs/design.md");
        assert_eq!(ranked[1].relevance_score, 1.0);
    }

    const HCD9: &str = "HCD.9 Perform Deliberate Practice with Feedback";
    const GOALS5: &str = "GOALS.5 Organize focused joint work with a complete OKR practice";

    /// A thesaurus shaped like the FPF export: every alias maps to the concept's
    /// `nterm` (its file stem) and `url` (its path under a `kg/` root, which is
    /// not the haystack root the tests search).
    fn fpf_thesaurus() -> terraphim_types::Thesaurus {
        let mut thesaurus = terraphim_types::Thesaurus::new("fpf".to_string());
        let concepts: [(u64, &str, &str, &[&str]); 2] = [
            (
                619,
                HCD9,
                "kg/human-capability",
                &[
                    "hcd.9",
                    "deliberate practice",
                    "perform deliberate practice with feedback",
                ],
            ),
            (843, GOALS5, "kg/management", &["goals.5", "okr"]),
        ];
        for (id, nterm, dir, aliases) in concepts {
            let term = terraphim_types::NormalizedTerm::new(id, nterm.into())
                .with_url(format!("{dir}/{nterm}.md"));
            for alias in aliases.iter().copied().chain(std::iter::once(nterm)) {
                thesaurus.insert(alias.into(), term.clone());
            }
        }
        thesaurus
    }

    /// The concept's own file is written first and every neighbour sorts before
    /// it by path, so neither retrieval order nor a path tie-break can put it
    /// first. 30 neighbours per concept exceed the old `max_results * 5` pool.
    #[cfg(feature = "code-search")]
    fn write_fpf_fixture(root: &std::path::Path) {
        let concepts = [
            (
                "human-capability",
                HCD9,
                "synonyms:: HCD.9, deliberate practice, Perform Deliberate Practice with Feedback",
                ["A.", "HCD.1", "HCD.2"],
            ),
            (
                "management",
                GOALS5,
                "synonyms:: GOALS.5, OKR",
                ["A.", "GOALS.1", "GOALS.3"],
            ),
        ];
        for (dir, name, synonyms, neighbour_prefixes) in concepts {
            let dir = root.join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(format!("{name}.md")),
                format!("# {name}\n\n{synonyms}\n\nThe pattern itself.\n"),
            )
            .unwrap();
            for prefix in neighbour_prefixes {
                for i in 0..10 {
                    std::fs::write(
                        dir.join(format!("{prefix}{i} Neighbour.md")),
                        format!("# {prefix}{i} Neighbour\n\n- Related: [[{name}]]\n"),
                    )
                    .unwrap();
                }
            }
        }
    }

    #[cfg(feature = "code-search")]
    async fn search_docs(
        thesaurus: terraphim_types::Thesaurus,
        root: &std::path::Path,
        query: &str,
        max_results: usize,
    ) -> Vec<RetrievedChunk> {
        HybridSearcher::new("test-role".to_string(), thesaurus)
            .expect("build hybrid searcher")
            .with_search_path(root.to_path_buf())
            .search(
                query,
                &GrepOptions {
                    haystack: Haystack::Docs,
                    max_results,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed")
            .doc_results
    }

    /// #555: at `-n 5` the concept's own KG file must be rank 1, above the
    /// neighbours whose Relations lines link to it with every alias.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn concept_own_file_ranks_first_at_small_max_results() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        write_fpf_fixture(tmp.path());

        for (query, own) in [("deliberate practice", HCD9), ("OKR", GOALS5)] {
            let chunks = search_docs(fpf_thesaurus(), tmp.path(), query, 5).await;
            let sources: Vec<(&str, f64)> = chunks
                .iter()
                .map(|c| (c.source.as_str(), c.relevance_score))
                .collect();
            assert_eq!(chunks.len(), 5, "{query}: {sources:?}");
            let own_file = format!("{own}.md");
            assert!(
                chunks[0].source.ends_with(&own_file),
                "{query}: own file must be rank 1, got {sources:?}"
            );
            assert_eq!(
                chunks[0].line_start,
                Some(1),
                "{query}: the heading is the best own-file chunk, got {sources:?}"
            );
            let own_count = chunks
                .iter()
                .take_while(|c| c.source.ends_with(&own_file))
                .count();
            assert!(
                chunks[own_count..]
                    .iter()
                    .all(|c| !c.source.ends_with(&own_file)
                        && c.relevance_score < chunks[own_count - 1].relevance_score),
                "{query}: own-file chunks must strictly outrank link mentions, got {sources:?}"
            );
        }
    }

    /// #555: without a thesaurus nothing is boosted, so scores keep their
    /// meaning (every grep chunk is 1.0) and no KG tie-break reorders them.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn search_without_thesaurus_keeps_base_scores() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        write_fpf_fixture(tmp.path());

        let chunks = search_docs(
            terraphim_types::Thesaurus::new("empty".to_string()),
            tmp.path(),
            "deliberate practice",
            5,
        )
        .await;

        assert_eq!(chunks.len(), 5);
        assert!(
            chunks.iter().all(|c| c.relevance_score == 1.0),
            "non-KG scores must stay at the base score: {:?}",
            chunks
                .iter()
                .map(|c| (&c.source, c.relevance_score))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn boost_without_concepts_keeps_retrieval_order() {
        let chunks = vec![
            chunk("z.md", "deliberate practice", 1.0),
            chunk("a.md", "deliberate practice", 1.0),
            chunk(&format!("{HCD9}.md"), "deliberate practice", 1.0),
        ];
        let files =
            ConceptFiles::from_concepts(&[concept("deliberate practice", 1.0)], &fpf_thesaurus());

        let ranked = boost_chunks_with_kg(chunks, &[], &files);

        let order: Vec<&str> = ranked.iter().map(|c| c.source.as_str()).collect();
        assert_eq!(order, vec!["z.md", "a.md", &format!("{HCD9}.md")]);
        assert!(
            files.contains_source(order[2]),
            "fixture must include an own file"
        );
        assert!(ranked.iter().all(|c| c.relevance_score == 1.0));
    }

    #[test]
    fn kg_ties_break_on_defining_line_then_path() {
        let chunks = vec![
            chunk("b.md", "- Related: [[Retry Policy]]", 1.0),
            chunk("c.md", "synonyms:: retry policy", 1.0),
            chunk("a.md", "- Related: [[Retry Policy]]", 1.0),
        ];
        let concepts = vec![concept("retry policy", 1.0)];

        let ranked = boost_chunks_with_kg(chunks, &concepts, &ConceptFiles::default());

        let order: Vec<&str> = ranked.iter().map(|c| c.source.as_str()).collect();
        assert_eq!(order, vec!["c.md", "a.md", "b.md"]);
        assert!(ranked[0].relevance_score > ranked[1].relevance_score);
        assert_eq!(ranked[1].relevance_score, ranked[2].relevance_score);
    }

    #[test]
    fn concept_files_match_nterm_or_url_stem_case_insensitively() {
        let mut thesaurus = terraphim_types::Thesaurus::new("t".to_string());
        thesaurus.insert(
            "backoff".into(),
            terraphim_types::NormalizedTerm::new(1, "backoff".into())
                .with_url("kg/network/Retry Backoff.md".to_string()),
        );

        let files = ConceptFiles::from_concepts(&[concept("backoff", 1.0)], &thesaurus);

        assert!(files.contains_source("docs/backoff.md"), "nterm stem");
        assert!(
            files.contains_source("network/retry backoff.md"),
            "url stem"
        );
        assert!(!files.contains_source("network/backoff-notes.md"));
        assert!(
            !ConceptFiles::from_concepts(&[concept("unrelated", 1.0)], &thesaurus)
                .contains_source("backoff.md")
        );
    }

    #[test]
    fn test_grep_options_default() {
        let options = GrepOptions::default();
        assert_eq!(options.haystack, Haystack::All);
        assert_eq!(options.context_lines, 0);
        assert_eq!(options.max_results, 50);
        assert!(!options.force_rlm);
        assert!(!options.include_answer);
    }
}
