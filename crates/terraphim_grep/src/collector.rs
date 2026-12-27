//! Turns fff-search matches into candidate chunks, in path and line order.
//!
//! The collector counts every matching line it is given, and keeps text only
//! for the lines that fit the limit (terraphim-clients#676).

use crate::hybrid_searcher::RetrievedChunk;

#[cfg(feature = "code-search")]
use std::{borrow::Cow, collections::BTreeMap, ops::Range, path::Path};

#[cfg(feature = "code-search")]
use fff_search::{Constraint, FilePicker, GrepMatch, GrepMode, GrepResult, GrepSearchOptions};

#[cfg(feature = "code-search")]
use crate::{
    hybrid_searcher::{Haystack, chunk_haystack, is_lockfile_path},
    passages::SearchedRoot,
};

/// A chunk that is ranked before the cut to the result limit, and the number of
/// matching lines it stands for.
pub(crate) type Candidate = (RetrievedChunk, usize);

/// What a search found under one search root.
#[derive(Default)]
pub(crate) struct RootMatches {
    pub(crate) candidates: Vec<Candidate>,
    /// Matching lines, including those that are not among the candidates.
    pub(crate) matches_found: usize,
    pub(crate) is_lower_bound: bool,
    pub(crate) skipped_files: Vec<String>,
    #[cfg(feature = "code-search")]
    pub(crate) searched: Option<SearchedRoot>,
}

#[cfg(feature = "code-search")]
impl RootMatches {
    /// Whether matching lines were found that are not among the candidates.
    pub(crate) fn leaves_lines_out(&self) -> bool {
        let kept: usize = self.candidates.iter().map(|(_, lines)| lines).sum();
        self.matches_found > kept
    }

    /// Add what was found in later files, keeping at most `limit` candidates.
    pub(crate) fn append(&mut self, later: RootMatches, limit: usize) {
        let free = limit.saturating_sub(self.candidates.len());
        self.candidates
            .extend(later.candidates.into_iter().take(free));
        self.matches_found += later.matches_found;
        self.is_lower_bound |= later.is_lower_bound;
        self.skipped_files.extend(later.skipped_files);
    }
}

/// The most matching lines that one search counts in one file. A larger result
/// limit raises it, so it never limits what is returned.
///
/// fff-search is asked for one line more. If that line exists, it is dropped and
/// the count is a lower bound: a file with 1001 matching lines or more is
/// reported as "at least 1000", one with exactly 1000 as "1000".
#[cfg(feature = "code-search")]
const MATCHES_COUNTED_PER_FILE: usize = 1000;

#[cfg(feature = "code-search")]
pub(crate) struct Collector<'a> {
    pub(crate) base: &'a Path,
    pub(crate) haystack: Haystack,
    pub(crate) context_lines: usize,
    /// Larger files are not searched, nor read for context.
    pub(crate) max_file_size: u64,
    /// The most candidates to keep.
    pub(crate) limit: usize,
    pub(crate) found: RootMatches,
}

#[cfg(feature = "code-search")]
impl Collector<'_> {
    fn matches_per_file(&self) -> usize {
        self.limit.saturating_add(1).max(MATCHES_COUNTED_PER_FILE)
    }

    /// Options that find every line up to the count per file, and one more that
    /// shows whether the count is complete. They ask for no context: fff-search
    /// would collect it for the dropped matches too.
    pub(crate) fn grep_options(&self) -> GrepSearchOptions {
        GrepSearchOptions {
            max_file_size: self.max_file_size,
            max_matches_per_file: self.matches_per_file().saturating_add(1),
            smart_case: true,
            page_limit: usize::MAX,
            mode: GrepMode::PlainText,
            time_budget_ms: 0,
            before_context: 0,
            after_context: 0,
            classify_definitions: false,
            ..GrepSearchOptions::default()
        }
    }

    /// Search the files of `picker` for every pattern group; see
    /// `alias_grep_patterns`.
    pub(crate) fn add_pattern_groups(
        &mut self,
        picker: &FilePicker,
        groups: &[Vec<String>],
        constraints: &[Constraint<'_>],
    ) {
        let options = self.grep_options();
        let results = groups
            .iter()
            .map(|group| {
                let patterns: Vec<&str> = group.iter().map(String::as_str).collect();
                picker.multi_grep(&patterns, constraints, &options)
            })
            .collect();
        self.add_results(picker, results);
    }

    /// Add one or more searches of the same files. A line that several of them
    /// match counts once.
    pub(crate) fn add_results(&mut self, picker: &FilePicker, results: Vec<GrepResult<'_>>) {
        let matches_per_file = self.matches_per_file();
        let mut by_file: BTreeMap<String, Vec<GrepMatch>> = BTreeMap::new();
        for result in results {
            let mut matches = result.matches.into_iter().peekable();
            for (index, file) in result.files.iter().enumerate() {
                let mut of_file: Vec<GrepMatch> =
                    std::iter::from_fn(|| matches.next_if(|m| m.file_index == index)).collect();
                let source = file.relative_path(picker);
                // Belt and braces: constraints already excluded these, but a
                // future fff-search change must not silently re-admit them.
                if is_lockfile_path(&source) {
                    continue;
                }
                // Decided per search: two complete searches can find more
                // lines together than one may count.
                if of_file.len() > matches_per_file {
                    of_file.truncate(matches_per_file);
                    self.found.is_lower_bound = true;
                }
                by_file.entry(source).or_default().extend(of_file);
            }
        }

        for (source, mut matches) in by_file {
            matches.sort_by_key(|m| m.line_number);
            matches.dedup_by_key(|m| m.line_number);
            self.found.matches_found += matches.len();
            self.keep_first(&source, &matches);
        }
    }

    /// Keep the matches of one file that still fit the limit.
    fn keep_first(&mut self, source: &str, matches: &[GrepMatch]) {
        if self.found.candidates.len() >= self.limit {
            return;
        }
        let file = (self.context_lines > 0).then(|| {
            FileLines::read(&self.base.join(source), self.max_file_size).unwrap_or_default()
        });
        let mut last_place = None;
        for m in matches {
            let (before, after) = match &file {
                Some(file) => file.around(m, self.context_lines),
                None => (0..0, 0..0),
            };
            let line = m.line_number as usize;
            // Without requested context, fff-search still adds the further
            // lines that a pattern with a line break matches.
            let after_count = match &file {
                Some(_) => after.len(),
                None => m.context_after.len(),
            };
            let place = (line.saturating_sub(before.len()).max(1), line + after_count);

            // Matches whose context reaches both ends of the file give the
            // same chunk. It takes one place under the limit, not several.
            if last_place == Some(place)
                && let Some((_, matching_lines)) = self.found.candidates.last_mut()
            {
                *matching_lines += 1;
                continue;
            }
            if self.found.candidates.len() >= self.limit {
                return;
            }
            last_place = Some(place);

            let matched = std::iter::once(Cow::from(m.line_content.as_str()));
            let text: Vec<Cow<'_, str>> = match &file {
                Some(file) => before
                    .map(|index| file.text(index))
                    .chain(matched)
                    .chain(after.map(|index| file.text(index)))
                    .collect(),
                None => matched
                    .chain(m.context_after.iter().map(|line| line.as_str().into()))
                    .collect(),
            };
            let chunk = RetrievedChunk {
                content: text.join("\n"),
                source: source.to_string(),
                line_start: Some(place.0),
                line_end: Some(place.1),
                relevance_score: 1.0,
                haystack: chunk_haystack(self.haystack, source),
            };
            self.found.candidates.push((chunk, 1));
        }
    }
}

/// The first `max_bytes` bytes of a file, which can have grown since it was
/// listed.
#[cfg(feature = "code-search")]
pub(crate) fn read_up_to(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;

    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max_bytes)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The lines of a file, for the context around its matches (ripgrep `-C`
/// semantics, clamped at the file edges). Text comes out as fff-search gives
/// it: without the line terminator and at most 512 bytes long.
#[cfg(feature = "code-search")]
#[derive(Default)]
struct FileLines {
    bytes: Vec<u8>,
    lines: Vec<Range<usize>>,
}

#[cfg(feature = "code-search")]
impl FileLines {
    /// `MAX_LINE_DISPLAY_LEN` in fff-search 0.11.0 (`src/grep/sink.rs`).
    const MAX_LINE_BYTES: usize = 512;

    fn read(path: &Path, max_bytes: u64) -> std::io::Result<Self> {
        let bytes = read_up_to(path, max_bytes)?;
        let mut lines = Vec::new();
        let mut start = 0;
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            let text = line.strip_suffix(b"\n").unwrap_or(line);
            let text = text.strip_suffix(b"\r").unwrap_or(text);
            lines.push(start..start + text.len());
            start += line.len();
        }
        Ok(Self { bytes, lines })
    }

    /// Indexes of up to `count` lines before and after the line of the match.
    /// This is one line even if the pattern has a line break: fff-search 0.11.0
    /// gives only the line on which such a match starts, as `line_content`. The
    /// further lines come out as context.
    fn around(&self, m: &GrepMatch, count: usize) -> (Range<usize>, Range<usize>) {
        let first = (m.line_number as usize)
            .saturating_sub(1)
            .min(self.lines.len());
        let next = (first + 1).min(self.lines.len());
        (
            first.saturating_sub(count)..first,
            next..next.saturating_add(count).min(self.lines.len()),
        )
    }

    fn text(&self, index: usize) -> Cow<'_, str> {
        let line = &self.bytes[self.lines[index].clone()];
        let mut end = line.len().min(Self::MAX_LINE_BYTES);
        // Do not cut inside a UTF-8 character.
        while end > 0 && line.get(end).is_some_and(|byte| byte & 0xC0 == 0x80) {
            end -= 1;
        }
        String::from_utf8_lossy(&line[..end])
    }
}
