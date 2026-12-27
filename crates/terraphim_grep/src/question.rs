//! Question terms and ranked windows, as pure functions (#679).
//!
//! A natural-language question rarely occurs in a file as one phrase. This
//! module splits it into terms, cuts each file into windows of
//! [`WINDOW_LINES`] lines, ranks the windows in two ways, joins the rankings
//! and fills a token budget with the best windows.
//!
//! Every public function takes `(path, text)` pairs and does no file access. The
//! paths must be distinct. The order of the pairs does not change any result:
//! all ties are broken by path, then line.
//!
//! A search over many files does not hold their text. It keeps the
//! [`WindowCounts`] of each file, which [`Needles::count`] takes from the text,
//! and ranks them in a [`WindowIndex`]. The public functions do the same.

use std::collections::{BTreeSet, HashMap, HashSet};

/// Number of lines in a window. The last window of a file may be shorter.
pub const WINDOW_LINES: usize = 40;

/// Estimated tokens of the passages that a search returns for a question.
pub const SEARCH_TOKEN_BUDGET: usize = 8_000;

/// Estimated tokens of the passages that go to the model.
pub const ANSWER_TOKEN_BUDGET: usize = 32_000;

/// A run of consecutive lines in one file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Window {
    /// Path of the file, as given by the caller.
    pub source: String,
    /// First line of the window, counted from 1.
    pub line_start: usize,
    /// Last line of the window, counted from 1 and included.
    pub line_end: usize,
}

/// Splits a question into the terms to search for, in order of appearance.
///
/// Each word gives itself, then its parts at `_`, `.` and `-`. A suffix
/// `ing`, `ed`, `es` or `s` is stripped when four characters stay before it.
pub fn question_terms(question: &str) -> Vec<String> {
    let mut seen_words = HashSet::new();
    let mut seen_terms = HashSet::new();
    let mut terms = Vec::new();
    let lowercase = question.to_lowercase();
    let words = lowercase
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '-')))
        .map(|word| word.trim_end_matches('.'))
        .filter(|word| is_term(word));
    for word in words {
        if !seen_words.insert(word) {
            continue;
        }
        for item in std::iter::once(word).chain(word.split(['_', '.', '-'])) {
            let term = stem(item);
            if is_term(term) && seen_terms.insert(term.to_string()) {
                terms.push(term.to_string());
            }
        }
    }
    terms
}

/// Ranks the windows that hold at least one of the terms, rare terms first.
///
/// A term matches as a case-insensitive substring. Its weight is
/// `ln(1 + windows / windows_with_the_term)`. A window scores the weights of
/// its terms plus a quarter of the weights of all terms in its file.
pub fn rare_order(files: &[(&str, &str)], terms: &[String]) -> Vec<Window> {
    let (windows, index) = index_files(files, &Needles::of_terms(terms));
    pick(&windows, &index.rare_ranking())
}

/// BM25 score of every window for the question, in path and line order.
///
/// The question is cut into tokens like the text. It does not go through
/// [`question_terms`].
pub fn bm25_scores(files: &[(&str, &str)], question: &str) -> Vec<(Window, f64)> {
    let (windows, index) = index_files(files, &Needles::of_question(question));
    windows.into_iter().zip(index.bm25()).collect()
}

/// Ranks the windows with a BM25 score above zero.
pub fn bm25_order(files: &[(&str, &str)], question: &str) -> Vec<Window> {
    let (windows, index) = index_files(files, &Needles::of_question(question));
    pick(&windows, &ranking(&index.bm25()))
}

/// Joins the [`rare_order`] of the question terms and the [`bm25_order`] by
/// reciprocal rank.
pub fn joined_order(files: &[(&str, &str)], question: &str) -> Vec<Window> {
    let (windows, index) = index_files(files, &Needles::of_question(question));
    pick(&windows, &index.joined_ranking())
}

/// Chooses windows from the best down until the token budget is full, and
/// returns them in path and line order.
///
/// A window that does not fit is skipped. The token count is an estimate: the
/// bytes of the window divided by 4, rounded up, plus 12 for its header.
/// Measured on this repository, a token is 4.35 bytes of Rust and 3.93 bytes of
/// Markdown, so the real count can be a little over the budget.
///
/// Windows in `ranked` that are not windows of `files` are ignored.
pub fn fill_budget(files: &[(&str, &str)], ranked: &[Window], budget: usize) -> Vec<Window> {
    let (windows, index) = index_files(files, &Needles::of_terms(&[]));
    let mut positions: HashMap<&Window, usize> = windows.iter().zip(0..).collect();
    // Removing the window also keeps a repeated one from being taken twice.
    let ranked: Vec<usize> = ranked
        .iter()
        .filter_map(|window| positions.remove(window))
        .collect();
    pick(&windows, &index.choose(&ranked, budget, usize::MAX))
}

/// Words too common in questions to search for.
const TERM_STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "at", "be", "by", "can", "did", "do", "does", "find", "for", "from",
    "get", "how", "in", "is", "it", "its", "me", "of", "on", "or", "show", "tell", "that", "the",
    "this", "to", "was", "what", "when", "where", "which", "who", "why", "with", "you", "your",
];

/// Words that BM25 does not count.
const TOKEN_STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "in", "is", "it", "of",
    "on", "or", "that", "the", "this", "to", "was", "what", "when", "where", "which", "who", "why",
    "with",
];

const BM25_K1: f64 = 1.5;
const BM25_B: f64 = 0.75;
const FILE_WEIGHT: f64 = 0.25;
const RANK_OFFSET: f64 = 60.0;
const BYTES_PER_TOKEN: usize = 4;
const HEADER_TOKENS: usize = 12;

/// A window of one file together with its text.
struct Cut<'a> {
    line_start: usize,
    line_end: usize,
    text: &'a str,
}

/// Cuts the text of one file into windows, in line order.
fn cut(text: &str) -> Vec<Cut<'_>> {
    let (mut start, mut end, mut first_line, mut lines) = (0, 0, 1, 0);
    let mut cuts = Vec::new();
    let mut rest = text.split_inclusive('\n').peekable();
    while let Some(line) = rest.next() {
        end += line.len();
        lines += 1;
        if lines == WINDOW_LINES || rest.peek().is_none() {
            let slice = &text[start..end];
            cuts.push(Cut {
                line_start: first_line,
                line_end: first_line + lines - 1,
                text: slice.strip_suffix('\n').unwrap_or(slice),
            });
            start = end;
            first_line += lines;
            lines = 0;
        }
    }
    cuts
}

/// What the rankings need to know about a window, without its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowCounts {
    pub(crate) line_start: usize,
    pub(crate) line_end: usize,
    /// Bytes of text, for the budget.
    bytes: usize,
    /// Tokens that BM25 counts.
    length: usize,
    /// How often each query token occurs.
    frequencies: Vec<u32>,
    /// Whether the window holds each term.
    held: Vec<bool>,
}

/// What to count in the windows.
pub(crate) struct Needles {
    /// Lowercase terms for the rare-term ranking.
    terms: Vec<String>,
    /// Query tokens for BM25, sorted: they are found by binary search, and
    /// their scores are added in the same order on every run.
    tokens: Vec<String>,
}

impl Needles {
    pub(crate) fn of_question(question: &str) -> Self {
        let lowercase = question.to_lowercase();
        let tokens: BTreeSet<&str> = tokens(&lowercase).collect();
        Self {
            tokens: tokens.into_iter().map(str::to_string).collect(),
            ..Self::of_terms(&question_terms(question))
        }
    }

    fn of_terms(terms: &[String]) -> Self {
        Self {
            terms: terms.iter().map(|term| term.to_lowercase()).collect(),
            tokens: Vec::new(),
        }
    }

    /// Counts for every window of a file, in line order.
    pub(crate) fn count(&self, text: &str) -> Vec<WindowCounts> {
        cut(text)
            .iter()
            .map(|window| self.count_window(window))
            .collect()
    }

    fn count_window(&self, window: &Cut) -> WindowCounts {
        let text = window.text.to_lowercase();
        let mut length = 0;
        let mut frequencies = vec![0; self.tokens.len()];
        for token in tokens(&text) {
            length += 1;
            if let Ok(slot) = self.tokens.binary_search_by(|own| own.as_str().cmp(token)) {
                frequencies[slot] += 1;
            }
        }
        let held = self
            .terms
            .iter()
            .map(|term| {
                // A term must lie within one line. The first test is only faster.
                text.contains(term) && text.lines().any(|line| line.contains(term))
            })
            .collect();
        WindowCounts {
            line_start: window.line_start,
            line_end: window.line_end,
            bytes: window.text.len(),
            length,
            frequencies,
            held,
        }
    }

    /// The text of the window that `counted` describes, from a later read of the
    /// file. `None` when these lines no longer have the same counts.
    #[cfg(feature = "code-search")]
    pub(crate) fn text_of<'a>(&self, counted: &WindowCounts, text: &'a str) -> Option<&'a str> {
        cut(text)
            .into_iter()
            .find(|window| window.line_start == counted.line_start)
            .filter(|window| self.count_window(window) == *counted)
            .map(|window| window.text)
    }
}

/// The counted windows of all files. Windows are named by their position. Files
/// go in in path order, so the lower position wins a tie.
#[derive(Default)]
pub(crate) struct WindowIndex {
    /// Each window with the number of its file.
    windows: Vec<(usize, WindowCounts)>,
    files: usize,
}

impl WindowIndex {
    pub(crate) fn push_file(&mut self, windows: Vec<WindowCounts>) {
        let file = self.files;
        self.windows
            .extend(windows.into_iter().map(|window| (file, window)));
        self.files += 1;
    }

    /// The number of the file, counted from 0 in `push_file` order, and the
    /// counts of a window.
    #[cfg(feature = "code-search")]
    pub(crate) fn window(&self, position: usize) -> (usize, &WindowCounts) {
        let (file, window) = &self.windows[position];
        (*file, window)
    }

    /// See [`rare_order`].
    fn rare_ranking(&self) -> Vec<usize> {
        let terms = self.windows.first().map_or(0, |(_, w)| w.held.len());
        let weights: Vec<f64> = (0..terms)
            .map(
                |t| match self.windows.iter().filter(|(_, w)| w.held[t]).count() {
                    0 => 0.0,
                    count => (1.0 + self.windows.len() as f64 / count as f64).ln(),
                },
            )
            .collect();
        let weigh = |held: &[bool]| -> f64 {
            held.iter()
                .zip(&weights)
                .filter(|&(&held, _)| held)
                .map(|(_, weight)| weight)
                .sum()
        };
        let mut scores = Vec::with_capacity(self.windows.len());
        for file in self.windows.chunk_by(|(a, _), (b, _)| a == b) {
            let in_file: Vec<bool> = (0..terms)
                .map(|t| file.iter().any(|(_, window)| window.held[t]))
                .collect();
            let file_weight = weigh(&in_file);
            scores.extend(file.iter().map(|(_, window)| match weigh(&window.held) {
                0.0 => 0.0,
                own => own + FILE_WEIGHT * file_weight,
            }));
        }
        ranking(&scores)
    }

    /// BM25 score of each window.
    fn bm25(&self) -> Vec<f64> {
        let total = self.windows.len() as f64;
        let average = self.windows.iter().map(|(_, w)| w.length).sum::<usize>() as f64 / total;
        let slots = self.windows.first().map_or(0, |(_, w)| w.frequencies.len());
        let idf: Vec<f64> = (0..slots)
            .map(|slot| {
                let holds = |window: &WindowCounts| window.frequencies[slot] > 0;
                let df = self.windows.iter().filter(|(_, w)| holds(w)).count() as f64;
                (1.0 + (total - df + 0.5) / (df + 0.5)).ln()
            })
            .collect();
        self.windows
            .iter()
            .map(|(_, window)| {
                window
                    .frequencies
                    .iter()
                    .zip(&idf)
                    // A token in the window means the average length is above zero.
                    .filter(|&(&tf, _)| tf > 0)
                    .map(|(&tf, idf)| {
                        let tf = f64::from(tf);
                        let length = window.length as f64;
                        let norm = BM25_K1 * (1.0 - BM25_B + BM25_B * length / average);
                        idf * tf * (BM25_K1 + 1.0) / (tf + norm)
                    })
                    // Not `sum`, which gives -0.0 when no token is in the window.
                    .fold(0.0, |sum, score| sum + score)
            })
            .collect()
    }

    /// See [`joined_order`].
    pub(crate) fn joined_ranking(&self) -> Vec<usize> {
        let mut joined = vec![0.0; self.windows.len()];
        for order in [self.rare_ranking(), ranking(&self.bm25())] {
            for (position, window) in order.into_iter().enumerate() {
                joined[window] += 1.0 / (RANK_OFFSET + position as f64);
            }
        }
        ranking(&joined)
    }

    /// Takes at most `limit` windows that fit the token budget from the best
    /// down, and returns them in path and line order. See [`fill_budget`].
    pub(crate) fn choose(&self, ranked: &[usize], budget: usize, limit: usize) -> Vec<usize> {
        let mut left = budget;
        let mut chosen: Vec<usize> = ranked
            .iter()
            .copied()
            .filter(|&window| {
                let bytes = self.windows[window].1.bytes;
                let tokens = bytes.div_ceil(BYTES_PER_TOKEN) + HEADER_TOKENS;
                let fits = tokens <= left;
                if fits {
                    left -= tokens;
                }
                fits
            })
            .take(limit)
            .collect();
        chosen.sort_unstable();
        chosen
    }
}

/// Counts the needles in every window of `files`, sorted by path and line.
fn index_files(files: &[(&str, &str)], needles: &Needles) -> (Vec<Window>, WindowIndex) {
    let mut files = files.to_vec();
    files.sort_by_key(|&(source, _)| source);
    let mut windows = Vec::new();
    let mut index = WindowIndex::default();
    for (source, text) in files {
        let counts = needles.count(text);
        windows.extend(counts.iter().map(|window| Window {
            source: source.to_string(),
            line_start: window.line_start,
            line_end: window.line_end,
        }));
        index.push_file(counts);
    }
    (windows, index)
}

fn is_term(word: &str) -> bool {
    word.chars().count() >= 3 && !TERM_STOP_WORDS.contains(&word)
}

/// Strips the one suffix that leaves the shortest stem of four characters or
/// more.
fn stem(word: &str) -> &str {
    ["ing", "ed", "es", "s"]
        .iter()
        .filter_map(|suffix| word.strip_suffix(suffix))
        .find(|stem| stem.chars().count() >= 4)
        .unwrap_or(word)
}

/// Indices of the scores above zero, best first, ties in index order.
fn ranking(scores: &[f64]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..scores.len()).filter(|&i| scores[i] > 0.0).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    order
}

fn pick(windows: &[Window], order: &[usize]) -> Vec<Window> {
    order.iter().map(|&i| windows[i].clone()).collect()
}

/// The words of a lowercase text that BM25 counts.
fn tokens(lowercase: &str) -> impl Iterator<Item = &str> {
    lowercase
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|token| token.len() >= 2 && !TOKEN_STOP_WORDS.contains(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLDEN: &str = include_str!("../tests/fixtures/question_golden.json");

    #[derive(serde::Deserialize)]
    struct Golden {
        window_lines: usize,
        cases: Vec<Case>,
    }

    #[derive(serde::Deserialize)]
    struct Case {
        question: String,
        files: std::collections::BTreeMap<String, String>,
        terms: Vec<String>,
        rare_order: Vec<(String, usize)>,
        bm25_scores: Vec<(String, usize, f64)>,
        bm25_order: Vec<(String, usize)>,
        joined_order: Vec<(String, usize)>,
    }

    impl Case {
        fn pairs(&self) -> Vec<(&str, &str)> {
            self.files
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str()))
                .collect()
        }
    }

    fn golden() -> Golden {
        serde_json::from_str(GOLDEN).expect("golden vectors parse")
    }

    /// The golden vectors count windows from 0.
    fn keys(windows: &[Window]) -> Vec<(String, usize)> {
        windows
            .iter()
            .map(|w| (w.source.clone(), (w.line_start - 1) / WINDOW_LINES))
            .collect()
    }

    fn sources(windows: &[Window]) -> Vec<&str> {
        windows.iter().map(|w| w.source.as_str()).collect()
    }

    fn terms(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn golden_terms() {
        for case in golden().cases {
            assert_eq!(
                question_terms(&case.question),
                case.terms,
                "{}",
                case.question
            );
        }
    }

    #[test]
    fn golden_rare_order() {
        let golden = golden();
        assert_eq!(golden.window_lines, WINDOW_LINES);
        for case in golden.cases {
            let got = rare_order(&case.pairs(), &case.terms);
            assert_eq!(keys(&got), case.rare_order, "{}", case.question);
        }
    }

    #[test]
    fn golden_bm25_scores_and_order() {
        for case in golden().cases {
            let scores = bm25_scores(&case.pairs(), &case.question);
            assert_eq!(scores.len(), case.bm25_scores.len(), "{}", case.question);
            for ((window, score), (source, index, expected)) in scores.iter().zip(&case.bm25_scores)
            {
                assert_eq!(
                    keys(std::slice::from_ref(window)),
                    [(source.clone(), *index)]
                );
                assert!(
                    (score - expected).abs() < 1e-6,
                    "{source} {index}: {score} != {expected}"
                );
            }
            let order = bm25_order(&case.pairs(), &case.question);
            assert_eq!(keys(&order), case.bm25_order, "{}", case.question);
        }
    }

    #[test]
    fn golden_joined_order() {
        for case in golden().cases {
            let got = joined_order(&case.pairs(), &case.question);
            assert_eq!(keys(&got), case.joined_order, "{}", case.question);
        }
    }

    #[test]
    fn terms_of_a_plain_question() {
        assert_eq!(
            question_terms("Why does reading the git status slow the session updates?"),
            terms(&["read", "git", "statu", "slow", "session", "updat"])
        );
    }

    #[test]
    fn terms_of_identifiers_keep_the_word_and_its_parts() {
        assert_eq!(
            question_terms("read_git_status or fff-search? Open main.rs."),
            terms(&[
                "read_git_statu",
                "read",
                "git",
                "statu",
                "fff-search",
                "fff",
                "search",
                "open",
                // The whole word ends in "s" too, and stays a substring match.
                "main.r",
                "main",
            ])
        );
    }

    #[test]
    fn a_suffix_is_stripped_only_when_four_characters_stay() {
        assert_eq!(
            question_terms("sing uses used tested boxes żółwing"),
            terms(&["sing", "uses", "used", "test", "boxe", "żółw"])
        );
    }

    #[test]
    fn terms_of_unicode_text_count_characters_not_bytes() {
        assert_eq!(
            question_terms("Zażółć żó GRÖSSE_wert, 日本語テキスト — İstanbul!"),
            terms(&[
                "zażółć",
                "grösse_wert",
                "grösse",
                "wert",
                "日本語テキスト",
                // Lowercase "İ" is "i" and a combining dot, which is no letter.
                "stanbul",
            ])
        );
    }

    #[test]
    fn empty_and_stop_word_questions_have_no_terms() {
        assert!(question_terms("").is_empty());
        assert!(question_terms(" ... - _ ?! ").is_empty());
        assert!(question_terms("What is the and of, and how do you find it?").is_empty());
    }

    #[test]
    fn windows_are_forty_lines_and_the_last_may_be_shorter() {
        let text = "needle\n".repeat(81);
        let got = rare_order(&[("a", &text), ("empty", "")], &terms(&["needle"]));
        let lines: Vec<_> = got.iter().map(|w| (w.line_start, w.line_end)).collect();
        assert_eq!(lines, [(1, 40), (41, 80), (81, 81)]);
    }

    #[test]
    fn a_rare_term_ranks_above_a_common_one() {
        let files = [
            ("a", "common"),
            ("b", "common"),
            ("c", "common"),
            ("d", "Rare"),
        ];
        let got = rare_order(&files, &terms(&["common", "rare"]));
        assert_eq!(sources(&got), ["d", "a", "b", "c"]);
    }

    /// Two windows: a = "apple apple banana" (3 tokens), b = "banana cherry"
    /// (2 tokens). "the" and "x" are not tokens. N = 2, average length 2.5.
    ///
    /// idf(apple) = ln(1 + (2 - 1 + 0.5) / (1 + 0.5)) = ln 2
    /// idf(banana) = ln(1 + (2 - 2 + 0.5) / (2 + 0.5)) = ln 1.2
    /// norm(a) = 1.5 * (0.25 + 0.75 * 3 / 2.5) = 1.725
    /// norm(b) = 1.5 * (0.25 + 0.75 * 2 / 2.5) = 1.275
    /// a = ln 2 * 2 * 2.5 / (2 + 1.725) + ln 1.2 * 1 * 2.5 / (1 + 1.725)
    /// b = ln 1.2 * 1 * 2.5 / (1 + 1.275)
    #[test]
    fn bm25_matches_a_hand_worked_example() {
        let files = [("a", "apple apple banana x"), ("b", "the banana, Cherry")];
        let scores = bm25_scores(&files, "The apple banana apple?");
        let a = 2f64.ln() * 5.0 / 3.725 + 1.2f64.ln() * 2.5 / 2.725;
        let b = 1.2f64.ln() * 2.5 / 2.275;
        assert!((scores[0].1 - a).abs() < 1e-12, "{}", scores[0].1);
        assert!((scores[1].1 - b).abs() < 1e-12, "{}", scores[1].1);
    }

    #[test]
    fn windows_without_any_token_score_zero() {
        let files = [("a", "-\n."), ("b", "")];
        let scores = bm25_scores(&files, "anything");
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].1, 0.0);
        assert!(scores[0].1.is_sign_positive(), "not -0.0");
        assert!(bm25_order(&files, "anything").is_empty());
    }

    /// "cat" is a substring of both windows, so the rare-term ranking ties and
    /// gives a, b. Only b has the token "cat", so BM25 gives b. The joined
    /// scores are a = 1/60 and b = 1/61 + 1/60.
    #[test]
    fn joined_ranking_adds_reciprocal_ranks() {
        let files = [("a", "concatenate"), ("b", "one cat"), ("c", "dog")];
        assert_eq!(sources(&rare_order(&files, &terms(&["cat"]))), ["a", "b"]);
        assert_eq!(sources(&bm25_order(&files, "cat")), ["b"]);
        assert_eq!(sources(&joined_order(&files, "cat")), ["b", "a"]);
    }

    #[test]
    fn bm25_tokens_are_two_bytes_or_more_and_have_their_own_stop_words() {
        let files = [("a", "\u{17c}"), ("b", "x"), ("c", "as"), ("d", "can")];
        let scored: Vec<_> = bm25_scores(&files, "\u{17c} x as can")
            .iter()
            .map(|(_, score)| *score > 0.0)
            .collect();
        assert_eq!(scored, [true, false, false, true]);
    }

    /// "can" is a stop word for the terms but a token for BM25, and "cat" is in
    /// "concatenate". Each ranking holds one window, so both score 1/60.
    #[test]
    fn a_tie_in_the_joined_ranking_goes_to_the_first_path() {
        for (a, b) in [("can", "concatenate"), ("concatenate", "can")] {
            let mut files = [("a", a), ("b", b)];
            for _ in 0..files.len() {
                files.reverse();
                assert_eq!(sources(&joined_order(&files, "can cat")), ["a", "b"]);
            }
        }
    }

    #[test]
    fn ties_do_not_depend_on_the_input_order() {
        let text = "needle\n".repeat(2 * WINDOW_LINES);
        let mut files = [("c", text.as_str()), ("a", &text), ("b", &text)];
        let expected = [
            ("a", 1),
            ("a", 41),
            ("b", 1),
            ("b", 41),
            ("c", 1),
            ("c", 41),
        ];
        for _ in 0..files.len() {
            files.rotate_left(1);
            for reversed in [false, true] {
                let mut input = files;
                if reversed {
                    input.reverse();
                }
                for order in [
                    rare_order(&input, &terms(&["needle"])),
                    bm25_order(&input, "needle"),
                    joined_order(&input, "needle"),
                ] {
                    let got: Vec<_> = order
                        .iter()
                        .map(|w| (w.source.as_str(), w.line_start))
                        .collect();
                    assert_eq!(got, expected);
                }
            }
        }
    }

    #[test]
    fn budget_is_never_exceeded_and_a_large_window_is_skipped() {
        let (small, large, medium) = ("x".repeat(39), "x".repeat(4000), "x".repeat(400));
        // 22, 1012 and 112 estimated tokens.
        let files = [("a", medium.as_str()), ("b", &large), ("c", &small)];
        let mut ranked = rare_order(&files, &terms(&["x"]));
        ranked.sort_by_key(|w| std::cmp::Reverse(w.source.clone()));
        assert_eq!(sources(&ranked), ["c", "b", "a"]);

        let chosen = |budget| fill_budget(&files, &ranked, budget);
        assert_eq!(sources(&chosen(134)), ["a", "c"]);
        assert_eq!(sources(&chosen(133)), ["c"]);
        assert_eq!(sources(&chosen(21)), [""; 0]);
        assert_eq!(sources(&chosen(usize::MAX)), ["a", "b", "c"]);
    }

    #[test]
    fn budget_output_is_in_file_order_without_repeats() {
        let text = "needle\n".repeat(81);
        let files = [("a", text.as_str())];
        let mut ranked = rare_order(&files, &terms(&["needle"]));
        ranked.reverse();
        ranked.extend(ranked.clone());
        let got: Vec<_> = fill_budget(&files, &ranked, 10_000)
            .iter()
            .map(|w| w.line_start)
            .collect();
        assert_eq!(got, [1, 41, 81]);
    }
}
