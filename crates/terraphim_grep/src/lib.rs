//! # terraphim_grep
//!
//! Hybrid search combining knowledge-graph concept expansion with ripgrep-backed
//! full-text search. Runs both pipelines concurrently via `tokio::spawn` and
//! merges results ranked by KG relevance boost and BM25 score.
//!
//! ## Quick start
//!
//! ```rust,ignore
//! use terraphim_grep::{TerraphimGrep, GrepOptions};
//! use std::sync::Arc;
//!
//! # async fn example() -> anyhow::Result<()> {
//! # let searcher = Arc::new(terraphim_grep::HybridSearcher::default());
//! # let judge = Arc::new(terraphim_grep::SufficiencyJudge::default());
//! let grep = TerraphimGrep::new(searcher, judge);
//! let options = GrepOptions::default();
//! let results = grep.search("query", options).await?;
//! # Ok(())
//! # }
//! ```

// The workspace is a forbid-soundness project: no `unsafe` in the library or
// binary target of this crate (terraphim-clients#447, #310). The integration
// tests under `tests/` are separate crates and keep their own, listed
// exceptions - see the `no_new_unsafe_sites` guard.
#![forbid(unsafe_code)]

mod collector;
pub mod error;
#[cfg(feature = "code-search")]
mod file_list;
mod folder;
pub mod hybrid_searcher;
pub mod kg_curation;
#[cfg(feature = "llm")]
pub mod openrouter_client;
#[cfg(feature = "code-search")]
mod passages;
pub mod path_guard;
pub mod question;
pub mod rlm_context;
#[cfg(feature = "code-search")]
pub mod rule_check;
pub mod signatures;
pub mod sufficiency_judge;

use std::sync::Arc;

pub use error::{Result, TerraphimGrepError};
pub use folder::{
    FolderSearchArgumentError, FolderSearchResult, search_folder, search_folder_source,
};
pub use hybrid_searcher::{
    ConceptFiles, DEFAULT_KG_BOOST_WEIGHT, FileMatch, GrepOptions, Haystack, HybridResults,
    HybridSearcher, KgConcept, RetrievedChunk, SearchTruncation, boost_chunks_with_kg,
    score_kg_boost, search_file_names,
};
pub use kg_curation::KgCurationRlm;
pub use path_guard::reject_hostile_tree;
pub use rlm_context::RlmContext;
pub use signatures::{AnswerWithCitations, Citation, Match, NewConcept, RlmSignature};
pub use sufficiency_judge::{
    HeuristicThresholds, Sufficiency, SufficiencyJudge, SufficiencyMetrics,
};

#[derive(Debug, Clone, serde::Serialize)]
pub struct GrepResult {
    pub chunks: Vec<RetrievedChunk>,
    pub answer: Option<AnswerWithCitations>,
    pub concepts: Vec<KgConcept>,
    pub sufficiency: SufficiencyState,
    /// Human-readable explanation of the sufficiency decision, including the
    /// measurements and thresholds behind it. Refs #87.
    pub sufficiency_explanation: String,
    pub stats: GrepStats,
    /// Files in the searched haystack that were too large to search (at or
    /// over fff-search's 256 KiB fresh-mmap threshold), relative to their
    /// search root. They were skipped, not searched: a query can match text in
    /// them that no chunk reports.
    pub skipped_files: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub enum SufficiencyState {
    SearchOnly,
    RlmSynthesis,
    RlmInsufficient,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct GrepStats {
    pub search_latency_ms: u64,
    pub rlm_latency_ms: Option<u64>,
    pub chunks_returned: usize,
    pub kg_hits: usize,
}

/// How the chunks of a search were found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum MatchedBy {
    /// Lines that hold the query as one phrase. Also reported when nothing was
    /// found at all.
    Phrase,
    /// Passages ranked for the words of the query (#679).
    Question,
}

/// The result of [`TerraphimGrep::search_phrase_or_question`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SearchOutcome {
    pub result: GrepResult,
    /// Counts matching lines for a phrase, and passages for a question.
    pub truncation: SearchTruncation,
    pub matched_by: MatchedBy,
}

pub struct TerraphimGrep {
    hybrid_searcher: Arc<HybridSearcher>,
    sufficiency_judge: Arc<SufficiencyJudge>,
    #[cfg(feature = "llm")]
    kg_curation: Option<Arc<KgCurationRlm>>,
    #[cfg(feature = "llm")]
    llm_client: Option<Arc<dyn terraphim_service::llm::LlmClient>>,
}

impl TerraphimGrep {
    #[cfg(feature = "llm")]
    pub fn new(
        hybrid_searcher: Arc<HybridSearcher>,
        sufficiency_judge: Arc<SufficiencyJudge>,
    ) -> Self {
        Self {
            hybrid_searcher,
            sufficiency_judge,
            kg_curation: None,
            llm_client: None,
        }
    }

    #[cfg(not(feature = "llm"))]
    pub fn new(
        hybrid_searcher: Arc<HybridSearcher>,
        sufficiency_judge: Arc<SufficiencyJudge>,
    ) -> Self {
        Self {
            hybrid_searcher,
            sufficiency_judge,
        }
    }

    #[cfg(feature = "llm")]
    pub fn with_kg_curation(mut self, kg_curation: Arc<KgCurationRlm>) -> Self {
        self.kg_curation = Some(kg_curation);
        self
    }

    #[cfg(feature = "llm")]
    pub fn with_llm_client(
        mut self,
        llm_client: Arc<dyn terraphim_service::llm::LlmClient>,
    ) -> Self {
        self.llm_client = Some(llm_client);
        self
    }

    /// Whether the caller explicitly asked for LLM synthesis.
    ///
    /// RLM synthesis is opt-in: merely having an API key in the environment must not
    /// turn a millisecond-scale grep into a multi-second LLM round trip. Only
    /// `--force-rlm` (`force_rlm`) or `--answer` (`include_answer`) enable it.
    ///
    /// See terraphim/terraphim-clients#81.
    fn rlm_requested(options: &GrepOptions) -> bool {
        options.force_rlm || options.include_answer
    }

    /// Maximum tokens for the RLM synthesis completion.
    ///
    /// Reasoning models (e.g. DeepSeek V4 Flash, o1, o3) spend a substantial
    /// fraction of their token budget on chain-of-thought reasoning before
    /// emitting any content. A 2000-token cap is routinely exhausted by the
    /// reasoning phase alone, leaving `content: null` in the response and
    /// producing an empty synthesis. 8000 accommodates the reasoning overhead
    /// while still bounding latency and cost.
    ///
    /// Override via the `TERRAPHIM_GREP_MAX_TOKENS` environment variable.
    #[cfg(feature = "llm")]
    fn rlm_max_tokens() -> u32 {
        let raw = std::env::var("TERRAPHIM_GREP_MAX_TOKENS").ok();
        Self::rlm_max_tokens_from(raw.as_deref())
    }

    /// Parse the RLM token cap from an optional raw value.
    ///
    /// Pure, so the parsing rules can be tested without mutating the process
    /// environment. Mutating it is `unsafe` and racy: this crate has no
    /// serial_test, so a test that set `TERRAPHIM_GREP_MAX_TOKENS` raced with
    /// the fff-search and libgit2 readers in the same binary
    /// (terraphim-clients#373, #440).
    #[cfg(feature = "llm")]
    fn rlm_max_tokens_from(raw: Option<&str>) -> u32 {
        raw.and_then(|value| value.parse().ok())
            .filter(|&tokens| tokens > 0)
            .unwrap_or(8000)
    }

    /// Build a `SearchOnly` result from chunks that were retrieved but not synthesised.
    fn search_only_result(
        chunks: Vec<RetrievedChunk>,
        hybrid_results: HybridResults,
        search_latency_ms: u64,
        explanation: String,
    ) -> GrepResult {
        let stats = GrepStats {
            search_latency_ms,
            rlm_latency_ms: None,
            chunks_returned: chunks.len(),
            kg_hits: hybrid_results.kg_concepts.len(),
        };

        GrepResult {
            chunks,
            answer: None,
            concepts: hybrid_results.kg_concepts,
            skipped_files: hybrid_results.skipped_files,
            sufficiency: SufficiencyState::SearchOnly,
            sufficiency_explanation: explanation,
            stats,
        }
    }

    pub async fn search(&self, query: &str, options: GrepOptions) -> Result<GrepResult> {
        let (result, _) = self.search_with_truncation(query, options).await?;
        Ok(result)
    }

    /// Like [`TerraphimGrep::search`], and also reports whether matching lines
    /// were left out of the result (#676).
    pub async fn search_with_truncation(
        &self,
        query: &str,
        options: GrepOptions,
    ) -> Result<(GrepResult, SearchTruncation)> {
        let start = std::time::Instant::now();
        let phrase = self
            .hybrid_searcher
            .search_phrase(query, &options)
            .await
            .map_err(TerraphimGrepError::SearchFailed)?;
        let result = self
            .phrase_result(query, options, phrase.results, start)
            .await?;
        Ok((result, phrase.truncation))
    }

    /// Like [`TerraphimGrep::search_with_truncation`], and answers a question
    /// that matches nothing as a phrase with the passages that rank best for its
    /// words (#679).
    ///
    /// A query is a question when it has three or more words, not counting file
    /// filters such as `*.md`, and at least two different words give
    /// [`question::question_terms`]. The passages are windows of
    /// [`question::WINDOW_LINES`] lines of the same files, in path and line
    /// order. They fill [`question::SEARCH_TOKEN_BUDGET`], or
    /// [`question::ANSWER_TOKEN_BUDGET`] when the options ask for the model, and
    /// number at most `max_results`.
    pub async fn search_phrase_or_question(
        &self,
        query: &str,
        options: GrepOptions,
    ) -> Result<SearchOutcome> {
        let start = std::time::Instant::now();
        let phrase = self
            .hybrid_searcher
            .search_phrase(query, &options)
            .await
            .map_err(TerraphimGrepError::SearchFailed)?;

        #[cfg(feature = "code-search")]
        if phrase.truncation.matches_found == 0
            && let Some(question) = passages::Question::parse(query)
        {
            let ranked = passages::RankedPassages::rank(&question, phrase.searched)
                .map_err(TerraphimGrepError::SearchFailed)?;
            if ranked.count() > 0 {
                return self
                    .question_outcome(query, options, phrase.results, ranked, start)
                    .await;
            }
        }

        let result = self
            .phrase_result(query, options, phrase.results, start)
            .await?;
        Ok(SearchOutcome {
            result,
            truncation: phrase.truncation,
            matched_by: MatchedBy::Phrase,
        })
    }

    #[cfg(feature = "code-search")]
    async fn question_outcome(
        &self,
        query: &str,
        options: GrepOptions,
        phrase_results: HybridResults,
        ranked: passages::RankedPassages,
        start: std::time::Instant,
    ) -> Result<SearchOutcome> {
        let for_model = Self::rlm_requested(&options);
        let budget = if for_model {
            question::ANSWER_TOKEN_BUDGET
        } else {
            question::SEARCH_TOKEN_BUDGET
        };
        let chunks = ranked.read_best(budget, options.max_results, options.haystack);
        let returned = chunks.len();

        let result = if returned == 0 {
            // Every ranked passage is over a limit. There is no context for the
            // model, so this goes the way of a phrase that is not found.
            let mut result = self
                .phrase_result(query, options, phrase_results, start)
                .await?;
            if matches!(result.sufficiency, SufficiencyState::RlmInsufficient) {
                result.sufficiency_explanation = format!(
                    "No exact match; {} passages were ranked for the words of the question, but \
                     none could be returned within the result limit and the budget of {budget} \
                     tokens.",
                    ranked.count(),
                );
            }
            result
        } else if for_model {
            self.search_with_rlm_fallback(query, options, chunks, phrase_results, start, None)
                .await?
        } else {
            let explanation = format!(
                "No exact match; returning {returned} of {} passages ranked for the words of the \
                 question (pass --answer or --force-rlm to synthesise).",
                ranked.count(),
            );
            let search_latency_ms = start.elapsed().as_millis() as u64;
            Self::search_only_result(chunks, phrase_results, search_latency_ms, explanation)
        };
        Ok(SearchOutcome {
            result,
            truncation: SearchTruncation {
                truncated: returned < ranked.count(),
                matches_found: ranked.count(),
                matches_found_is_lower_bound: false,
                matches_returned: returned,
            },
            matched_by: MatchedBy::Question,
        })
    }

    async fn phrase_result(
        &self,
        query: &str,
        options: GrepOptions,
        hybrid_results: HybridResults,
        start: std::time::Instant,
    ) -> Result<GrepResult> {
        if options.force_rlm {
            self.search_with_rlm(query, options, hybrid_results, start)
                .await
        } else {
            self.judge_results(query, options, hybrid_results, start)
                .await
        }
    }

    async fn judge_results(
        &self,
        query: &str,
        options: GrepOptions,
        hybrid_results: HybridResults,
        start: std::time::Instant,
    ) -> Result<GrepResult> {
        let search_latency_ms = start.elapsed().as_millis() as u64;

        let (sufficiency, metrics) = self.sufficiency_judge.judge_with_aliases(
            &hybrid_results,
            query,
            Some(&self.hybrid_searcher.exact_query_aliases(query)),
        );
        let thresholds = self.sufficiency_judge.thresholds();

        match sufficiency {
            sufficiency_judge::Sufficiency::Sufficient(chunks) if Self::rlm_requested(&options) => {
                self.search_with_rlm_fallback(
                    query,
                    options,
                    chunks,
                    hybrid_results,
                    start,
                    Some(metrics),
                )
                .await
            }
            sufficiency_judge::Sufficiency::Sufficient(chunks) => Ok(Self::search_only_result(
                chunks,
                hybrid_results,
                search_latency_ms,
                format!(
                    "Results sufficient on their own: coverage {:.2} >= {:.2}, KG confidence \
                     {:.2} >= {:.2}, diversity {} >= {} across {} chunks; answered directly \
                     from search, no LLM was called.",
                    metrics.coverage,
                    thresholds.min_coverage,
                    metrics.kg_confidence,
                    thresholds.min_kg_confidence,
                    metrics.diversity,
                    thresholds.min_diversity,
                    metrics.chunk_count,
                ),
            )),
            sufficiency_judge::Sufficiency::NeedsSynthesis(chunks) => {
                if !Self::rlm_requested(&options) {
                    tracing::debug!(
                        "sufficiency judge requested synthesis; returning {} chunks search-only \
                         (pass --answer or --force-rlm to synthesise)",
                        chunks.len()
                    );
                    let mut below = Vec::new();
                    if metrics.coverage < thresholds.min_coverage {
                        below.push(format!(
                            "coverage {:.2} < {:.2}",
                            metrics.coverage, thresholds.min_coverage
                        ));
                    }
                    if metrics.kg_confidence < thresholds.min_kg_confidence {
                        below.push(format!(
                            "KG confidence {:.2} < {:.2}",
                            metrics.kg_confidence, thresholds.min_kg_confidence
                        ));
                    }
                    if metrics.diversity < thresholds.min_diversity {
                        below.push(format!(
                            "diversity {} < {}",
                            metrics.diversity, thresholds.min_diversity
                        ));
                    }
                    return Ok(Self::search_only_result(
                        chunks,
                        hybrid_results,
                        search_latency_ms,
                        format!(
                            "Found {} chunks but {}; returning search results only \
                             (pass --answer or --force-rlm to synthesise).",
                            metrics.chunk_count,
                            below.join(", "),
                        ),
                    ));
                }
                self.search_with_rlm_fallback(
                    query,
                    options,
                    chunks,
                    hybrid_results,
                    start,
                    Some(metrics),
                )
                .await
            }
            sufficiency_judge::Sufficiency::NeedsExpansion(mut chunks) => {
                if !Self::rlm_requested(&options) {
                    tracing::debug!(
                        "sufficiency judge requested expansion; returning {} chunks search-only \
                         (pass --answer or --force-rlm to synthesise)",
                        chunks.len()
                    );
                    return Ok(Self::search_only_result(
                        chunks,
                        hybrid_results,
                        search_latency_ms,
                        format!(
                            "Coverage of the query terms is low ({:.2} across {} chunks); the \
                             result set likely needs expansion. Returning search results only \
                             (pass --answer or --force-rlm to synthesise).",
                            metrics.coverage, metrics.chunk_count,
                        ),
                    ));
                }
                chunks.extend(hybrid_results.to_chunks_for(query));
                self.search_with_rlm_fallback(
                    query,
                    options,
                    chunks,
                    hybrid_results,
                    start,
                    Some(metrics),
                )
                .await
            }
            sufficiency_judge::Sufficiency::Insufficient(chunks) => {
                let stats = GrepStats {
                    search_latency_ms,
                    rlm_latency_ms: None,
                    chunks_returned: chunks.len(),
                    kg_hits: hybrid_results.kg_concepts.len(),
                };

                let explanation = if metrics.chunk_count == 0 && metrics.kg_hits == 0 {
                    "No chunks or knowledge-graph concepts matched the query; there is nothing \
                     to synthesise an answer from."
                        .to_string()
                } else {
                    format!(
                        "Only {} chunk(s) and {} KG concept(s) were retrieved; the minimum for \
                         a meaningful answer is {} chunks, and coverage was {:.2}. Too little \
                         evidence to synthesise -- try broadening the query or the searched paths.",
                        metrics.chunk_count,
                        metrics.kg_hits,
                        thresholds.min_results,
                        metrics.coverage,
                    )
                };

                Ok(GrepResult {
                    chunks,
                    answer: None,
                    concepts: hybrid_results.kg_concepts,
                    skipped_files: hybrid_results.skipped_files,
                    sufficiency: SufficiencyState::RlmInsufficient,
                    sufficiency_explanation: explanation,
                    stats,
                })
            }
        }
    }

    /// Sends the chunks to the model. `metrics` are those of the sufficiency
    /// judge, or `None` when the chunks are passages ranked for a question.
    #[cfg(feature = "llm")]
    async fn search_with_rlm_fallback(
        &self,
        query: &str,
        options: GrepOptions,
        chunks: Vec<RetrievedChunk>,
        hybrid_results: HybridResults,
        start: std::time::Instant,
        metrics: Option<SufficiencyMetrics>,
    ) -> Result<GrepResult> {
        let rlm_start = std::time::Instant::now();
        let measured = metrics.map(|metrics| {
            format!(
                "coverage {:.2}, KG confidence {:.2}",
                metrics.coverage, metrics.kg_confidence
            )
        });

        let ctx = RlmContext::new(query.to_string())
            .with_chunks(chunks.clone())
            .with_concepts(hybrid_results.kg_concepts.clone());

        let prompt = ctx.build_prompt();

        let task_instruction = if options.include_answer {
            format!(
                "{}\n\nSynthesise an answer based on the context above.",
                signatures::AnswerSignature {}.instructions()
            )
        } else {
            "List the relevant findings.\n\nProvide a brief answer based on the context above."
                .to_string()
        };

        let messages = vec![serde_json::json!({
            "role": "user",
            "content": format!("{}\n\n{}", prompt, task_instruction)
        })];

        let llm_response = if let Some(ref client) = self.llm_client {
            client
                .chat_completion(
                    messages,
                    terraphim_service::llm::ChatOptions {
                        max_tokens: Some(Self::rlm_max_tokens()),
                        temperature: Some(0.3),
                    },
                )
                .await
                .map_err(|e| TerraphimGrepError::RlmFailed(e.to_string()))?
        } else {
            // No LLM configured -- degrade gracefully to search-only rather than failing.
            // The chunks we already retrieved are still useful even without synthesis.
            // Callers that explicitly need synthesis can pass `force_rlm = true`; that path
            // still fails fast in `search_with_rlm`.
            let stats = GrepStats {
                search_latency_ms: start.elapsed().as_millis() as u64,
                rlm_latency_ms: None,
                chunks_returned: chunks.len(),
                kg_hits: hybrid_results.kg_concepts.len(),
            };
            let evidence = match measured {
                Some(measured) => format!("{} chunks, {measured}", chunks.len()),
                None => format!(
                    "no exact match, {} passages ranked for the words of the question",
                    chunks.len()
                ),
            };
            return Ok(GrepResult {
                sufficiency_explanation: format!(
                    "LLM synthesis was requested ({evidence}) but no LLM client is configured; \
                     returning the search results as-is."
                ),
                chunks,
                answer: None,
                concepts: hybrid_results.kg_concepts,
                skipped_files: hybrid_results.skipped_files,
                sufficiency: SufficiencyState::SearchOnly,
                stats,
            });
        };

        let rlm_latency_ms = rlm_start.elapsed().as_millis() as u64;
        let search_latency_ms = start.elapsed().as_millis() as u64;

        let answer = if options.include_answer {
            let signature = signatures::AnswerSignature {};
            match signature.parse(&llm_response) {
                Ok(a) => {
                    let citations = chunks
                        .iter()
                        .map(|c| Citation {
                            source: c.source.clone(),
                            line: c.line_start,
                            excerpt: c.content.chars().take(100).collect(),
                        })
                        .collect();
                    Some(signatures::AnswerWithCitations {
                        answer: a.answer,
                        citations,
                        confidence: a.confidence,
                    })
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        response_len = llm_response.len(),
                        "RLM synthesis produced an unparseable answer; the LLM response \
                         was empty or did not match the expected JSON format. The search \
                         chunks are still valid."
                    );
                    None
                }
            }
        } else {
            None
        };

        let stats = GrepStats {
            search_latency_ms,
            rlm_latency_ms: Some(rlm_latency_ms),
            chunks_returned: chunks.len(),
            kg_hits: hybrid_results.kg_concepts.len(),
        };

        if let Some(ref kg_curation) = self.kg_curation {
            let _ = kg_curation.extract_and_index(query, &llm_response).await;
        }

        let found = match measured {
            Some(measured) => format!("Found {} chunks ({measured})", chunks.len()),
            None => format!(
                "No exact match; {} passages ranked for the words of the question went to the LLM",
                chunks.len()
            ),
        };
        let sufficiency_explanation = if !options.include_answer {
            format!(
                "{found}; the LLM reviewed the context in {rlm_latency_ms}ms, but no structured \
                 answer was requested, so retrieved chunks are returned without an answer object."
            )
        } else if answer.is_some() {
            format!("{found}; the answer was synthesised by the LLM in {rlm_latency_ms}ms.")
        } else {
            format!(
                "{found}; the LLM response could not be parsed as a structured answer, so no \
                 answer object is returned. Retrieved chunks remain valid."
            )
        };

        Ok(GrepResult {
            sufficiency_explanation,
            chunks,
            answer,
            concepts: hybrid_results.kg_concepts,
            skipped_files: hybrid_results.skipped_files,
            sufficiency: SufficiencyState::RlmSynthesis,
            stats,
        })
    }

    #[cfg(not(feature = "llm"))]
    async fn search_with_rlm_fallback(
        &self,
        _query: &str,
        _options: GrepOptions,
        _chunks: Vec<RetrievedChunk>,
        _hybrid_results: HybridResults,
        _start: std::time::Instant,
        _metrics: Option<SufficiencyMetrics>,
    ) -> Result<GrepResult> {
        Err(TerraphimGrepError::LlmNotConfigured(
            "LLM feature not enabled".to_string(),
        ))
    }

    async fn search_with_rlm(
        &self,
        query: &str,
        options: GrepOptions,
        hybrid_results: HybridResults,
        start: std::time::Instant,
    ) -> Result<GrepResult> {
        let (_sufficiency, metrics) = self.sufficiency_judge.judge_with_aliases(
            &hybrid_results,
            query,
            Some(&self.hybrid_searcher.exact_query_aliases(query)),
        );

        self.search_with_rlm_fallback(
            query,
            options,
            hybrid_results.to_chunks_for(query),
            hybrid_results,
            start,
            Some(metrics),
        )
        .await
    }

    pub fn stats(&self) -> GrepStats {
        GrepStats {
            search_latency_ms: 0,
            rlm_latency_ms: None,
            chunks_returned: 0,
            kg_hits: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "code-search")]
    use terraphim_types::Thesaurus;

    #[test]
    fn grep_result_serialises_sufficiency_explanation() {
        // Refs #87: the JSON contract carries a human-readable explanation
        // alongside the machine-readable sufficiency state.
        let result = GrepResult {
            chunks: vec![],
            answer: None,
            concepts: vec![],
            sufficiency: SufficiencyState::RlmInsufficient,
            sufficiency_explanation: "No chunks matched".to_string(),
            skipped_files: vec![],
            stats: GrepStats {
                search_latency_ms: 1,
                rlm_latency_ms: None,
                chunks_returned: 0,
                kg_hits: 0,
            },
        };
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["sufficiency"], "RlmInsufficient");
        assert_eq!(json["sufficiency_explanation"], "No chunks matched");
    }

    /// A local, in-process `LlmClient` that answers from a fixed string and counts calls.
    ///
    /// This is a real trait implementation, not a mocking framework: it performs the same
    /// contract as a network provider (returns the JSON envelope `AnswerSignature` expects)
    /// without leaving the process. The call counter is what lets a test assert that the
    /// RLM path was *not* entered -- the observable difference the #81 fix is about.
    #[cfg(all(feature = "llm", feature = "code-search"))]
    struct CountingLocalLlm {
        calls: std::sync::atomic::AtomicUsize,
        response: &'static str,
    }

    #[cfg(all(feature = "llm", feature = "code-search"))]
    impl CountingLocalLlm {
        fn new() -> Self {
            Self {
                calls: std::sync::atomic::AtomicUsize::new(0),
                response: r#"{"answer":"local synthesis","citations":[],"confidence":0.9}"#,
            }
        }

        fn with_response(response: &'static str) -> Self {
            Self {
                calls: std::sync::atomic::AtomicUsize::new(0),
                response,
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[cfg(all(feature = "llm", feature = "code-search"))]
    #[async_trait::async_trait]
    impl terraphim_service::llm::LlmClient for CountingLocalLlm {
        fn name(&self) -> &'static str {
            "counting-local"
        }

        async fn summarize(
            &self,
            _content: &str,
            _opts: terraphim_service::llm::SummarizeOptions,
        ) -> terraphim_service::Result<String> {
            Err(terraphim_service::ServiceError::Config(
                "summarize not supported by the local test client".to_string(),
            ))
        }

        async fn chat_completion(
            &self,
            _messages: Vec<serde_json::Value>,
            _opts: terraphim_service::llm::ChatOptions,
        ) -> terraphim_service::Result<String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.response.to_string())
        }
    }

    /// Build a corpus that the sufficiency judge classifies as `NeedsSynthesis`.
    ///
    /// With an empty thesaurus the KG confidence is always 0.0, so `Sufficient` is
    /// unreachable; five matching files clear `min_results = 3` and give coverage 1.0,
    /// which lands in the `NeedsSynthesis` branch. The precondition is asserted rather
    /// than assumed so a judge change surfaces as a clear failure here.
    #[cfg(all(feature = "llm", feature = "code-search"))]
    async fn needs_synthesis_fixture() -> (tempfile::TempDir, Arc<HybridSearcher>) {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        for i in 0..5 {
            let path = tmp.path().join(format!("file_{i}.rs"));
            std::fs::write(&path, format!("fn target_{i}() {{ /* target */ }}\n")).unwrap();
        }

        let hybrid = Arc::new(
            HybridSearcher::new("test-role".to_string(), Thesaurus::new("t".to_string()))
                .expect("build hybrid searcher")
                .with_search_path(tmp.path().to_path_buf()),
        );

        let options = GrepOptions {
            haystack: Haystack::Code,
            max_results: 50,
            ..GrepOptions::default()
        };
        let results = hybrid
            .search("target", &options)
            .await
            .expect("hybrid search");
        let verdict = SufficiencyJudge::default().judge(&results, "target");
        assert!(
            matches!(verdict, Sufficiency::NeedsSynthesis(_)),
            "fixture precondition: judge must return NeedsSynthesis, got {verdict:?}"
        );

        (tmp, hybrid)
    }

    /// Regression: terraphim/terraphim-clients#81.
    ///
    /// A `NeedsSynthesis` verdict must NOT trigger a chat completion when the user asked
    /// for neither `--answer` nor `--force-rlm`. Before the fix, exporting
    /// `OPENROUTER_API_KEY` turned every such query into a ~20s LLM round trip.
    #[cfg(all(feature = "llm", feature = "code-search"))]
    #[tokio::test]
    async fn needs_synthesis_without_answer_skips_llm() {
        let (_tmp, hybrid) = needs_synthesis_fixture().await;
        let llm = Arc::new(CountingLocalLlm::new());

        let grep = TerraphimGrep::new(hybrid, Arc::new(SufficiencyJudge::default()))
            .with_llm_client(llm.clone());

        let result = grep
            .search(
                "target",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed");

        assert_eq!(llm.calls(), 0, "no LLM call without --answer/--force-rlm");
        assert!(
            matches!(result.sufficiency, SufficiencyState::SearchOnly),
            "expected SearchOnly, got {:?}",
            result.sufficiency
        );
        assert!(result.answer.is_none(), "no synthesis => no answer");
        assert!(!result.chunks.is_empty(), "chunks must still be returned");
        assert_eq!(result.stats.rlm_latency_ms, None, "no RLM latency recorded");
    }

    /// The opt-in path must still work: `--answer` on the same corpus synthesises.
    #[cfg(all(feature = "llm", feature = "code-search"))]
    #[tokio::test]
    async fn needs_synthesis_with_answer_invokes_llm() {
        let (_tmp, hybrid) = needs_synthesis_fixture().await;
        let llm = Arc::new(CountingLocalLlm::new());

        let grep = TerraphimGrep::new(hybrid, Arc::new(SufficiencyJudge::default()))
            .with_llm_client(llm.clone());

        let result = grep
            .search(
                "target",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    include_answer: true,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed");

        assert_eq!(llm.calls(), 1, "--answer must invoke the LLM exactly once");
        assert!(
            matches!(result.sufficiency, SufficiencyState::RlmSynthesis),
            "expected RlmSynthesis, got {:?}",
            result.sufficiency
        );
        let answer = result.answer.expect("--answer must produce an answer");
        assert_eq!(answer.answer, "local synthesis");
    }

    /// A malformed structured answer must not be reported as synthesised.
    #[cfg(all(feature = "llm", feature = "code-search"))]
    #[tokio::test]
    async fn needs_synthesis_with_answer_parse_failure_explains_no_answer_object() {
        let (_tmp, hybrid) = needs_synthesis_fixture().await;
        let llm = Arc::new(CountingLocalLlm::with_response("not json"));

        let grep = TerraphimGrep::new(hybrid, Arc::new(SufficiencyJudge::default()))
            .with_llm_client(llm.clone());

        let result = grep
            .search(
                "target",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    include_answer: true,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed");

        assert_eq!(llm.calls(), 1, "--answer must invoke the LLM exactly once");
        assert!(result.answer.is_none(), "unparseable JSON => no answer");
        assert!(
            result
                .sufficiency_explanation
                .contains("could not be parsed"),
            "explanation must describe parse failure, got: {}",
            result.sufficiency_explanation
        );
        assert!(
            !result
                .sufficiency_explanation
                .contains("answer was synthesised")
                && !result
                    .sufficiency_explanation
                    .contains("answer was synthesized"),
            "parse failure must not claim an answer was synthesised, got: {}",
            result.sufficiency_explanation
        );
    }

    /// `--force-rlm` alone (without `--answer`) must still reach the LLM.
    #[cfg(all(feature = "llm", feature = "code-search"))]
    #[tokio::test]
    async fn force_rlm_without_answer_invokes_llm() {
        let (_tmp, hybrid) = needs_synthesis_fixture().await;
        let llm = Arc::new(CountingLocalLlm::new());

        let grep = TerraphimGrep::new(hybrid, Arc::new(SufficiencyJudge::default()))
            .with_llm_client(llm.clone());

        let result = grep
            .search(
                "target",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    force_rlm: true,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed");

        assert_eq!(llm.calls(), 1, "--force-rlm must invoke the LLM");
        assert!(
            matches!(result.sufficiency, SufficiencyState::RlmSynthesis),
            "expected RlmSynthesis, got {:?}",
            result.sufficiency
        );
    }

    /// `--force-rlm` without `--answer` asks for findings, not a structured answer.
    #[cfg(all(feature = "llm", feature = "code-search"))]
    #[tokio::test]
    async fn force_rlm_without_answer_explains_no_structured_answer_requested() {
        let (_tmp, hybrid) = needs_synthesis_fixture().await;
        let llm = Arc::new(CountingLocalLlm::new());

        let grep = TerraphimGrep::new(hybrid, Arc::new(SufficiencyJudge::default()))
            .with_llm_client(llm.clone());

        let result = grep
            .search(
                "target",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    force_rlm: true,
                    include_answer: false,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed");

        assert_eq!(llm.calls(), 1, "--force-rlm must invoke the LLM");
        assert!(result.answer.is_none(), "no --answer => no answer object");
        assert!(
            result
                .sufficiency_explanation
                .contains("no structured answer was requested"),
            "explanation must state no structured answer was requested, got: {}",
            result.sufficiency_explanation
        );
        assert!(
            !result
                .sufficiency_explanation
                .contains("could not be parsed"),
            "no-answer mode must not claim parse failure, got: {}",
            result.sufficiency_explanation
        );
        assert!(
            !result
                .sufficiency_explanation
                .contains("answer was synthesised")
                && !result
                    .sufficiency_explanation
                    .contains("answer was synthesized"),
            "no-answer mode must not claim an answer was synthesised, got: {}",
            result.sufficiency_explanation
        );
    }

    /// `--force-rlm` without a configured client preserves the search-only fallback.
    #[cfg(all(feature = "llm", feature = "code-search"))]
    #[tokio::test]
    async fn force_rlm_without_client_returns_search_only_explanation() {
        let (_tmp, hybrid) = needs_synthesis_fixture().await;
        let grep = TerraphimGrep::new(hybrid, Arc::new(SufficiencyJudge::default()));

        let result = grep
            .search(
                "target",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    force_rlm: true,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed without LLM");

        assert!(
            matches!(result.sufficiency, SufficiencyState::SearchOnly),
            "expected SearchOnly, got {:?}",
            result.sufficiency
        );
        assert!(result.answer.is_none(), "no LLM client => no answer");
        assert!(
            result
                .sufficiency_explanation
                .contains("no LLM client is configured; returning the search results as-is"),
            "no-client explanation must be preserved, got: {}",
            result.sufficiency_explanation
        );
        assert!(
            !result
                .sufficiency_explanation
                .contains("no structured answer was requested")
                && !result
                    .sufficiency_explanation
                    .contains("could not be parsed"),
            "no-client path must not be conflated with RLM response wording, got: {}",
            result.sufficiency_explanation
        );
    }

    /// `rlm_max_tokens` defaults to 8000 and honours the env override.
    ///
    /// The parse itself is tested through the pure helper: mutating the
    /// process environment is `unsafe` and races with the other tests in this
    /// binary (there is no serial_test in this crate). Refs #440, #373.
    #[test]
    #[cfg(feature = "llm")]
    fn rlm_max_tokens_parses_without_touching_the_environment() {
        assert_eq!(
            TerraphimGrep::rlm_max_tokens_from(None),
            8000,
            "an absent override falls back to the default"
        );
        assert_eq!(
            TerraphimGrep::rlm_max_tokens_from(Some("4000")),
            4000,
            "a numeric override wins"
        );
        assert_eq!(
            TerraphimGrep::rlm_max_tokens_from(Some("not-a-number")),
            8000,
            "an unparsable override falls back to the default"
        );
        assert_eq!(
            TerraphimGrep::rlm_max_tokens_from(Some("0")),
            8000,
            "zero falls back to the default"
        );
        assert_eq!(
            TerraphimGrep::rlm_max_tokens_from(Some("")),
            8000,
            "an empty override falls back to the default"
        );
        assert_eq!(
            TerraphimGrep::rlm_max_tokens_from(Some("-1")),
            8000,
            "a negative override falls back to the default"
        );
    }

    /// The env-backed accessor still returns a usable cap, whatever the
    /// environment happens to hold.
    #[test]
    #[cfg(feature = "llm")]
    fn rlm_max_tokens_is_positive() {
        assert!(TerraphimGrep::rlm_max_tokens() > 0);
    }

    /// The opt-in predicate: only the two explicit flags enable synthesis.
    #[test]
    fn rlm_requested_only_for_explicit_flags() {
        let base = GrepOptions::default();
        assert!(
            !TerraphimGrep::rlm_requested(&base),
            "default is search-only"
        );

        assert!(TerraphimGrep::rlm_requested(&GrepOptions {
            include_answer: true,
            ..GrepOptions::default()
        }));
        assert!(TerraphimGrep::rlm_requested(&GrepOptions {
            force_rlm: true,
            ..GrepOptions::default()
        }));
        assert!(TerraphimGrep::rlm_requested(&GrepOptions {
            force_rlm: true,
            include_answer: true,
            ..GrepOptions::default()
        }));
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

    /// Regression for #2721: the Insufficient branch previously hardcoded `chunks_returned: 0`
    /// and `concepts: vec![]`, discarding KG boost data that was already computed.
    /// With a corpus of 2 files (below the default `min_results: 3`), the judge returns
    /// Insufficient. The result must reflect actual chunk count, not zero.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn insufficient_path_propagates_chunk_count() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        // Only 2 files -- below default min_results (3), forces Insufficient path.
        for i in 0..2 {
            let path = tmp.path().join(format!("sparse_{i}.rs"));
            std::fs::write(&path, format!("fn sparse_fn_{i}() {{ /* sparse */ }}\n")).unwrap();
        }

        let hybrid = HybridSearcher::new(
            "test-role".to_string(),
            terraphim_types::Thesaurus::new("t".to_string()),
        )
        .expect("build hybrid searcher")
        .with_search_path(tmp.path().to_path_buf());
        let judge = SufficiencyJudge::default(); // min_results = 3
        let grep = TerraphimGrep::new(Arc::new(hybrid), Arc::new(judge));

        let result = grep
            .search(
                "sparse",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed");

        // If the judge marked this Insufficient, chunks_returned must not be zero.
        // (Before the fix it was always 0, hiding how many partial results were found.)
        if matches!(result.sufficiency, SufficiencyState::RlmInsufficient) {
            assert_eq!(
                result.stats.chunks_returned,
                result.chunks.len(),
                "chunks_returned must equal actual chunk count in Insufficient path"
            );
            assert_eq!(
                result.stats.kg_hits,
                result.concepts.len(),
                "kg_hits must equal concept count in Insufficient path"
            );
        }
    }

    /// When `code-search` is enabled and the sufficiency judge requests synthesis but no
    /// `LlmClient` is wired, the searcher must degrade to `SearchOnly` rather than failing
    /// with `LlmNotConfigured`. This guards D005 (graceful fallback) -- the previous
    /// behaviour broke the CLI for any query that returned partial results.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn search_without_llm_degrades_to_search_only() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        for i in 0..5 {
            let path = tmp.path().join(format!("file_{i}.rs"));
            std::fs::write(&path, format!("fn target_{i}() {{ /* target */ }}\n")).unwrap();
        }

        let hybrid = HybridSearcher::new("test-role".to_string(), Thesaurus::new("t".to_string()))
            .expect("build hybrid searcher")
            .with_search_path(tmp.path().to_path_buf());
        let grep = TerraphimGrep::new(Arc::new(hybrid), Arc::new(SufficiencyJudge::default()));

        let result = grep
            .search(
                "target",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed without LLM");

        // The fff backend should have found at least one match -- if not the corpus is wrong.
        assert!(
            !result.chunks.is_empty(),
            "expected fff-search to return chunks from {:?}",
            tmp.path()
        );

        // Whether the judge picked `Sufficient` or `NeedsSynthesis` depends on coverage
        // heuristics, but the user-visible state must be one of the no-LLM-required ones.
        assert!(
            matches!(
                result.sufficiency,
                SufficiencyState::SearchOnly | SufficiencyState::RlmInsufficient
            ),
            "expected SearchOnly/RlmInsufficient, got {:?}",
            result.sufficiency
        );
        assert!(result.answer.is_none(), "no LLM -> no synthesised answer");
    }

    /// When no thesaurus is available, the searcher must still run the `fff-search` code path
    /// and return results with empty concepts. This is the "enhanced grep" failover mode.
    #[cfg(feature = "code-search")]
    #[tokio::test]
    async fn search_without_thesaurus_uses_fff_mode() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        for i in 0..3 {
            let path = tmp.path().join(format!("file_{i}.rs"));
            std::fs::write(&path, format!("fn target_{i}() {{ /* target */ }}\n")).unwrap();
        }

        // Empty thesaurus => no KG configuration.
        let thesaurus = Thesaurus::new("test-role".to_string());
        assert!(thesaurus.is_empty());

        let hybrid = HybridSearcher::new("test-role".to_string(), thesaurus)
            .expect("build hybrid searcher")
            .with_search_path(tmp.path().to_path_buf());
        let grep = TerraphimGrep::new(Arc::new(hybrid), Arc::new(SufficiencyJudge::default()));

        let result = grep
            .search(
                "target",
                GrepOptions {
                    haystack: Haystack::Code,
                    max_results: 50,
                    ..GrepOptions::default()
                },
            )
            .await
            .expect("search should succeed without thesaurus");

        assert!(
            !result.chunks.is_empty(),
            "expected fff-search to return chunks without KG"
        );
        assert!(
            result.concepts.is_empty(),
            "expected no KG concepts without thesaurus"
        );
        assert_eq!(result.stats.kg_hits, 0);
    }

    /// The RLM prompt for `include_answer` must embed the `AnswerSignature`
    /// JSON instructions so the model knows it must return structured output.
    #[test]
    fn test_answer_prompt_includes_json_instructions() {
        let prompt = "Query: test\n## Retrieved Context\nchunk".to_string();
        let include_answer = true;

        let task_instruction = if include_answer {
            format!(
                "{}\n\nSynthesise an answer based on the context above.",
                signatures::AnswerSignature {}.instructions()
            )
        } else {
            "List the relevant findings.\n\nProvide a brief answer based on the context above."
                .to_string()
        };

        let message = serde_json::json!({
            "role": "user",
            "content": format!("{}\n\n{}", prompt, task_instruction)
        });

        let content = message["content"].as_str().expect("content string");
        assert!(
            content.contains("\"answer\": the synthesised answer"),
            "prompt must embed AnswerSignature instructions"
        );
        assert!(
            content.contains("\"citations\": array of {source, line (optional), excerpt}"),
            "prompt must embed citation format"
        );
        assert!(
            content.contains("\"confidence\": a number between 0 and 1"),
            "prompt must embed confidence format"
        );
    }

    /// The non-answer path must NOT embed AnswerSignature instructions.
    #[test]
    fn test_list_prompt_excludes_json_instructions() {
        let prompt = "Query: test\n## Retrieved Context\nchunk".to_string();
        let include_answer = false;

        let task_instruction = if include_answer {
            format!(
                "{}\n\nSynthesise an answer based on the context above.",
                signatures::AnswerSignature {}.instructions()
            )
        } else {
            "List the relevant findings.\n\nProvide a brief answer based on the context above."
                .to_string()
        };

        let message = serde_json::json!({
            "role": "user",
            "content": format!("{}\n\n{}", prompt, task_instruction)
        });

        let content = message["content"].as_str().expect("content string");
        assert!(
            !content.contains("\"answer\": the synthesised answer"),
            "list prompt must not embed AnswerSignature instructions"
        );
        assert!(
            content.contains("List the relevant findings"),
            "list prompt must contain the list instruction"
        );
    }
}
