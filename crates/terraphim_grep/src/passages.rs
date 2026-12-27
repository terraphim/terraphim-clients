//! Ranked passages for a question that no line of the files holds as a phrase
//! (terraphim-clients#679).
//!
//! The files are the ones the phrase search has covered. Each is read once to
//! count the words of the question, and its text is dropped again. Only the
//! chosen windows are read a second time.

use std::collections::HashSet;
use std::path::PathBuf;

use fff_search::{
    Constraint, FFFQuery, FuzzyQuery, FuzzySearchOptions, GrepConfig, PaginationArgs, QueryParser,
};

use crate::file_list::{CheckedRoot, ListedFile, PICKER_CAPACITY, picker_over};
use crate::hybrid_searcher::{
    Haystack, RetrievedChunk, chunk_haystack, haystack_constraints, read_searched_file,
};
use crate::question::{Needles, WindowIndex, question_terms};

/// Shorter queries are searched as a phrase only.
const MIN_QUESTION_WORDS: usize = 3;

/// The files a phrase search has covered under one search root, before the
/// filters of the query.
pub(crate) struct SearchedRoot {
    pub(crate) root: CheckedRoot,
    pub(crate) haystack: Haystack,
    pub(crate) files: Vec<ListedFile>,
}

/// A query read as a question: the words to look for, and the file filters
/// (such as `*.md` or `src/`) that the phrase search applies too.
pub(crate) struct Question<'q> {
    text: String,
    filters: Vec<Constraint<'q>>,
}

impl<'q> Question<'q> {
    /// `None` when the query is too short, or only one of its words is worth
    /// searching for.
    pub(crate) fn parse(query: &'q str) -> Option<Self> {
        let parser = QueryParser::new(GrepConfig);
        let mut words = Vec::new();
        let mut filters = Vec::new();
        for word in query.split_whitespace() {
            match parser.parse_constraints(word).into_iter().next() {
                // The parser reads the `?` in "what is in src/main.rs?" as a
                // wildcard, and then no file would be left to search.
                Some(Constraint::Glob(_)) if word.ends_with('?') => words.push(word),
                Some(filter) => filters.push(filter),
                None => words.push(word),
            }
        }
        // Words with the same terms, such as "search" and "Searched?", are one.
        let different: HashSet<Vec<String>> = words
            .iter()
            .map(|word| question_terms(word))
            .filter(|terms| !terms.is_empty())
            .collect();
        (words.len() >= MIN_QUESTION_WORDS && different.len() >= 2).then(|| Self {
            text: words.join(" "),
            filters,
        })
    }
}

struct SourceFile {
    path: PathBuf,
    /// The path relative to its search root, as in every chunk.
    source: String,
}

impl SourceFile {
    /// A file that cannot be read has no windows.
    fn read(&self) -> String {
        match read_searched_file(&self.path) {
            Ok(bytes) => String::from_utf8(bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
            Err(error) => {
                tracing::debug!("cannot read {}: {error}", self.path.display());
                String::new()
            }
        }
    }
}

/// The windows of all files, ranked for one question.
pub(crate) struct RankedPassages {
    /// In path order. The files of the index have the same numbers.
    files: Vec<SourceFile>,
    needles: Needles,
    index: WindowIndex,
    /// Positions in the index, best first.
    ranking: Vec<usize>,
}

impl RankedPassages {
    pub(crate) fn rank(question: &Question, roots: Vec<SearchedRoot>) -> Result<Self, String> {
        let files = matching_files(roots, &question.filters)?;
        let needles = Needles::of_question(&question.text);
        let index = count_windows(&files, &needles)?;
        let ranking = index.joined_ranking();
        Ok(Self {
            files,
            needles,
            index,
            ranking,
        })
    }

    /// Number of windows with at least one word of the question.
    pub(crate) fn count(&self) -> usize {
        self.ranking.len()
    }

    /// Reads the best windows that fit the token budget, at most `limit`, in
    /// path and line order. A window whose counts have changed since it was
    /// ranked is left out.
    pub(crate) fn read_best(
        &self,
        budget: usize,
        limit: usize,
        haystack: Haystack,
    ) -> Vec<RetrievedChunk> {
        let chosen: Vec<_> = self
            .index
            .choose(&self.ranking, budget, limit)
            .into_iter()
            .map(|position| self.index.window(position))
            .collect();
        let mut chunks = Vec::with_capacity(chosen.len());
        for windows in chosen.chunk_by(|(a, _), (b, _)| a == b) {
            let file = &self.files[windows[0].0];
            let text = file.read();
            for (_, window) in windows {
                let Some(content) = self.needles.text_of(window, &text) else {
                    tracing::debug!("{} changed during the search", file.source);
                    continue;
                };
                chunks.push(RetrievedChunk {
                    content: content.to_string(),
                    source: file.source.clone(),
                    line_start: Some(window.line_start),
                    line_end: Some(window.line_end),
                    relevance_score: 1.0,
                    haystack: chunk_haystack(haystack, &file.source),
                });
            }
        }
        chunks
    }
}

/// The files that pass the haystack and the filters of the query, in path
/// order. A file under two search roots counts once.
fn matching_files(
    roots: Vec<SearchedRoot>,
    filters: &[Constraint<'_>],
) -> Result<Vec<SourceFile>, String> {
    let may_overlap = roots.len() > 1;
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for searched in roots {
        let base = searched.root.path();
        let real_base = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
        let mut constraints = haystack_constraints(searched.haystack);
        constraints.extend(filters.iter().cloned());
        let query = FFFQuery {
            raw_query: "",
            constraints,
            fuzzy_query: FuzzyQuery::Empty,
            location: None,
        };
        for step in searched.files.chunks(PICKER_CAPACITY) {
            let picker = picker_over(&searched.root, step)?;
            let everything = FuzzySearchOptions {
                pagination: PaginationArgs {
                    offset: 0,
                    limit: 0,
                },
                ..FuzzySearchOptions::default()
            };
            for item in picker.fuzzy_search(&query, None, everything).items {
                let source = item.relative_path(&picker);
                if may_overlap && !seen.insert(real_base.join(&source)) {
                    continue;
                }
                files.push(SourceFile {
                    path: picker.base_path().join(&source),
                    source,
                });
            }
        }
    }
    // Stable, so equal names stay in the order of their roots.
    files.sort_by(|a, b| a.source.cmp(&b.source));
    Ok(files)
}

/// Counts the needles in every file, on all processors. Thread `n` of `t` takes
/// every `t`-th file from the `n`-th on, so the result does not depend on which
/// thread is faster.
fn count_windows(files: &[SourceFile], needles: &Needles) -> Result<WindowIndex, String> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |threads| threads.get())
        .min(files.len());
    let counted = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|first| {
                let own_files = files.iter().skip(first).step_by(threads);
                scope.spawn(|| -> Vec<_> {
                    own_files.map(|file| needles.count(&file.read())).collect()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().map(Vec::into_iter))
            .collect::<Result<Vec<_>, _>>()
    });
    let mut counted = counted.map_err(|_| "A search thread panicked".to_string())?;
    let mut index = WindowIndex::default();
    for number in 0..files.len() {
        index.push_file(counted[number % threads].next().unwrap_or_default());
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::question::SEARCH_TOKEN_BUDGET;
    use std::path::Path;

    fn rank(base: &Path, names: &[&str]) -> RankedPassages {
        let files = names
            .iter()
            .map(|name| ListedFile {
                relative: name.to_string(),
                size: 100,
                is_binary: false,
            })
            .collect();
        let root = SearchedRoot {
            root: CheckedRoot::folder(base).unwrap(),
            haystack: Haystack::All,
            files,
        };
        let question = Question::parse("which zebra met the quagga").unwrap();
        RankedPassages::rank(&question, vec![root]).unwrap()
    }

    fn places(passages: &RankedPassages) -> Vec<(usize, usize)> {
        passages
            .read_best(SEARCH_TOKEN_BUDGET, usize::MAX, Haystack::All)
            .into_iter()
            .map(|chunk| (chunk.line_start.unwrap(), chunk.line_end.unwrap()))
            .collect()
    }

    /// 100 lines, so three windows.
    fn lines() -> Vec<String> {
        (1..=100).map(|n| format!("zebra quagga {n}\n")).collect()
    }

    #[test]
    fn a_file_that_changes_between_the_reads_gives_no_wrong_passage() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.md");
        let original = lines();
        std::fs::write(&path, original.concat()).unwrap();
        let passages = rank(tmp.path(), &["a.md"]);
        assert_eq!(passages.count(), 3);
        assert_eq!(places(&passages), [(1, 40), (41, 80), (81, 100)]);

        // The second window ends early and the third is gone.
        std::fs::write(&path, original[..60].concat()).unwrap();
        assert_eq!(places(&passages), [(1, 40)]);

        // A new line in front moves all the others. A window with the same counts
        // as before may stay, but only with the text these lines have now.
        let moved = [vec!["intro\n".to_string()], original].concat();
        std::fs::write(&path, moved.concat()).unwrap();
        for chunk in passages.read_best(SEARCH_TOKEN_BUDGET, usize::MAX, Haystack::All) {
            let lines = chunk.line_start.unwrap() - 1..chunk.line_end.unwrap();
            assert_eq!(format!("{}\n", chunk.content), moved[lines].concat());
        }

        std::fs::write(&path, "").unwrap();
        assert_eq!(places(&passages), []);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(places(&passages), []);
    }

    #[test]
    fn a_file_that_vanishes_before_the_first_read_has_no_passages() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("b.md"), lines().concat()).unwrap();
        let passages = rank(tmp.path(), &["a_gone.md", "b.md"]);
        assert_eq!(places(&passages), [(1, 40), (41, 80), (81, 100)]);
    }

    #[test]
    fn text_that_is_not_utf8_is_searched() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"caf\xe9 zebra\nquagga\n").unwrap();
        let passages = rank(tmp.path(), &["a.txt"]);
        let chunks = passages.read_best(SEARCH_TOKEN_BUDGET, 1, Haystack::All);
        assert_eq!(chunks[0].content, "caf\u{fffd} zebra\nquagga");
        assert_eq!(chunks[0].line_end, Some(2));
    }

    #[test]
    fn a_question_needs_three_words_and_two_that_are_searched_for() {
        let is_question = |query| Question::parse(query).is_some();
        assert!(is_question("why zebra quagga"));
        assert!(!is_question("  zebra\n quagga  "));
        assert!(!is_question("why the zebra"));
        assert!(!is_question("find the read_git_status"));
        assert!(!is_question("zebra Zebra? (zebra)"));
        assert!(!is_question(""));
    }

    #[test]
    fn file_filters_are_not_words_of_the_question() {
        let question = Question::parse("why zebra quagga *.md src/ !docs/").unwrap();
        assert_eq!(question.text, "why zebra quagga");
        assert_eq!(question.filters.len(), 3);
        assert!(Question::parse("zebra quagga *.md").is_none());

        let question = Question::parse("who calls zebra in src/a.rs?").unwrap();
        assert_eq!(question.text, "who calls zebra in src/a.rs?");
        assert!(question.filters.is_empty());
    }
}
