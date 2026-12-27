use super::hybrid_searcher::{HybridResults, RetrievedChunk};

#[derive(Debug, Clone)]
pub struct HeuristicThresholds {
    pub min_coverage: f64,
    pub min_kg_confidence: f64,
    pub min_diversity: usize,
    pub min_results: usize,
}

impl Default for HeuristicThresholds {
    fn default() -> Self {
        Self {
            min_coverage: 0.7,
            min_kg_confidence: 0.5,
            min_diversity: 2,
            min_results: 3,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Sufficiency {
    Sufficient(Vec<RetrievedChunk>),
    NeedsSynthesis(Vec<RetrievedChunk>),
    NeedsExpansion(Vec<RetrievedChunk>),
    Insufficient(Vec<RetrievedChunk>),
}

/// The measurements behind a [`Sufficiency`] decision.
///
/// Exposed so callers can explain *why* a query was (in)sufficient without
/// re-deriving the numbers or reading this module's source. Refs #87.
#[derive(Debug, Clone, Copy)]
pub struct SufficiencyMetrics {
    pub chunk_count: usize,
    pub kg_hits: usize,
    pub coverage: f64,
    pub kg_confidence: f64,
    pub diversity: usize,
}

pub struct SufficiencyJudge {
    thresholds: HeuristicThresholds,
}

impl SufficiencyJudge {
    pub fn new(thresholds: HeuristicThresholds) -> Self {
        Self { thresholds }
    }

    /// The thresholds the judge decides against (for explanations).
    pub fn thresholds(&self) -> &HeuristicThresholds {
        &self.thresholds
    }

    pub fn judge(&self, results: &HybridResults, query: &str) -> Sufficiency {
        self.judge_with_metrics(results, query).0
    }

    /// Like [`SufficiencyJudge::judge`], but also returns the measurements
    /// behind the decision.
    pub fn judge_with_metrics(
        &self,
        results: &HybridResults,
        query: &str,
    ) -> (Sufficiency, SufficiencyMetrics) {
        self.judge_with_aliases(results, query, None)
    }

    /// Use complete exact membership when the caller owns the thesaurus. `None`
    /// preserves the standalone judge API; `Some` separates evidence from the
    /// displayed concepts, including an empty set for non-exact queries.
    pub(crate) fn judge_with_aliases(
        &self,
        results: &HybridResults,
        query: &str,
        exact_aliases: Option<&[String]>,
    ) -> (Sufficiency, SufficiencyMetrics) {
        let chunks = results.to_chunks_for(query);
        let coverage = match exact_aliases {
            Some(aliases)
                if chunks.iter().any(|chunk| {
                    aliases.iter().any(|alias| {
                        super::hybrid_searcher::automata_concept_matches(&chunk.content, alias)
                    })
                }) =>
            {
                1.0
            }
            Some(_) => self.calculate_coverage(query, &chunks),
            None => self.calculate_semantic_coverage(query, &chunks, &results.kg_concepts),
        };

        let metrics = SufficiencyMetrics {
            chunk_count: chunks.len(),
            kg_hits: results.kg_concepts.len(),
            coverage,
            kg_confidence: self.calculate_kg_confidence(&results.kg_concepts),
            diversity: self.calculate_diversity(&chunks),
        };

        if chunks.is_empty() && results.kg_concepts.is_empty() {
            return (Sufficiency::Insufficient(vec![]), metrics);
        }

        if chunks.len() < self.thresholds.min_results {
            return (Sufficiency::Insufficient(chunks), metrics);
        }

        let decision = if metrics.coverage >= self.thresholds.min_coverage
            && metrics.kg_confidence >= self.thresholds.min_kg_confidence
            && metrics.diversity >= self.thresholds.min_diversity
        {
            Sufficiency::Sufficient(chunks)
        } else if metrics.coverage >= 0.3 && metrics.chunk_count > 0 {
            Sufficiency::NeedsSynthesis(chunks)
        } else if metrics.coverage > 0.0 {
            Sufficiency::NeedsExpansion(chunks)
        } else {
            Sufficiency::Insufficient(chunks)
        };
        (decision, metrics)
    }

    fn calculate_semantic_coverage(
        &self,
        query: &str,
        chunks: &[RetrievedChunk],
        concepts: &[super::hybrid_searcher::KgConcept],
    ) -> f64 {
        // Only an exact KG term can substitute its aliases. Compound queries
        // still require their literal terms; KG hits without retrieved evidence
        // cannot establish coverage.
        if concepts
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case(query.trim()))
            && chunks.iter().any(|chunk| {
                concepts.iter().any(|concept| {
                    super::hybrid_searcher::automata_concept_matches(&chunk.content, &concept.name)
                })
            })
        {
            return 1.0;
        }
        self.calculate_coverage(query, chunks)
    }

    fn calculate_coverage(&self, query: &str, chunks: &[RetrievedChunk]) -> f64 {
        if chunks.is_empty() {
            return 0.0;
        }

        let query_terms: std::collections::HashSet<String> =
            query.split_whitespace().map(|s| s.to_lowercase()).collect();

        if query_terms.is_empty() {
            return 1.0;
        }

        let mut covered_terms = 0usize;
        for term in &query_terms {
            let term_found = chunks.iter().any(|chunk| {
                chunk.content.to_lowercase().contains(term)
                    || chunk.source.to_lowercase().contains(term)
            });
            if term_found {
                covered_terms += 1;
            }
        }

        covered_terms as f64 / query_terms.len() as f64
    }

    fn calculate_kg_confidence(&self, kg_concepts: &[super::hybrid_searcher::KgConcept]) -> f64 {
        if kg_concepts.is_empty() {
            return 0.0;
        }

        let avg_score: f64 =
            kg_concepts.iter().map(|c| c.score).sum::<f64>() / kg_concepts.len() as f64;
        avg_score.min(1.0)
    }

    fn calculate_diversity(&self, chunks: &[RetrievedChunk]) -> usize {
        let haystacks: std::collections::HashSet<&str> =
            chunks.iter().map(|c| c.haystack).collect();
        haystacks.len()
    }
}

impl Default for SufficiencyJudge {
    fn default() -> Self {
        Self::new(HeuristicThresholds::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hybrid_searcher::KgConcept;

    fn make_chunk(content: &str, source: &str, haystack: &'static str) -> RetrievedChunk {
        RetrievedChunk {
            content: content.to_string(),
            source: source.to_string(),
            line_start: Some(1),
            line_end: Some(1),
            relevance_score: 0.8,
            haystack,
        }
    }

    #[test]
    fn test_empty_results_insufficient() {
        let judge = SufficiencyJudge::default();
        let results = HybridResults {
            skipped_files: vec![],
            code_results: vec![],
            doc_results: vec![],
            kg_concepts: vec![],
        };

        let sufficiency = judge.judge(&results, "test query");
        assert!(matches!(sufficiency, Sufficiency::Insufficient(_)));
    }

    #[test]
    fn test_low_results_insufficient() {
        let judge = SufficiencyJudge::default();
        let results = HybridResults {
            skipped_files: vec![],
            code_results: vec![make_chunk("test", "file.rs", "code")],
            doc_results: vec![],
            kg_concepts: vec![],
        };

        let sufficiency = judge.judge(&results, "test query");
        assert!(matches!(sufficiency, Sufficiency::Insufficient(_)));
    }

    #[test]
    fn test_high_coverage_sufficient() {
        let judge = SufficiencyJudge::default();
        let results = HybridResults {
            skipped_files: vec![],
            code_results: vec![
                make_chunk("retry configuration in test file", "retry.rs", "code"),
                make_chunk("backoff settings", "config.rs", "code"),
            ],
            doc_results: vec![make_chunk("retry docs", "docs.md", "docs")],
            kg_concepts: vec![KgConcept {
                id: 1,
                name: "retry".to_string(),
                display_value: None,
                score: 0.9,
            }],
        };

        let sufficiency = judge.judge(&results, "retry configuration");
        assert!(matches!(sufficiency, Sufficiency::Sufficient(_)));
    }

    #[test]
    fn test_coverage_calculation() {
        let judge = SufficiencyJudge::default();
        let chunks = vec![make_chunk("retry configuration", "file.rs", "code")];

        let coverage = judge.calculate_coverage("retry configuration", &chunks);
        assert!(coverage >= 0.9);

        let coverage2 = judge.calculate_coverage("missing term", &chunks);
        assert!(coverage2 < 0.5);
    }

    #[test]
    fn semantic_coverage_requires_exact_query_and_real_boundary_match() {
        let judge = SufficiencyJudge::default();
        let concepts = ["judgment", "decision"].map(|name| KgConcept {
            id: 1,
            name: name.into(),
            display_value: None,
            score: 1.0,
        });
        let chunks = vec![make_chunk("Decision: public preview", "brief.md", "code")];
        assert_eq!(
            judge.calculate_semantic_coverage("judgment", &chunks, &concepts),
            1.0
        );
        assert_eq!(
            judge.calculate_semantic_coverage("judgment missing", &chunks, &concepts),
            0.0
        );
        let unrelated = vec![make_chunk("indecision", "decision.md", "code")];
        assert_eq!(
            judge.calculate_semantic_coverage("judgment", &unrelated, &concepts),
            0.0
        );
        assert_eq!(
            judge.calculate_semantic_coverage("judgment", &[], &concepts),
            0.0
        );
    }

    #[test]
    fn test_diversity_calculation() {
        let judge = SufficiencyJudge::default();
        let chunks = vec![
            make_chunk("code result", "file.rs", "code"),
            make_chunk("code result 2", "file2.rs", "code"),
        ];
        assert_eq!(judge.calculate_diversity(&chunks), 1);

        let chunks2 = vec![
            make_chunk("code result", "file.rs", "code"),
            make_chunk("doc result", "file.md", "docs"),
        ];
        assert_eq!(judge.calculate_diversity(&chunks2), 2);
    }

    #[test]
    fn test_kg_confidence_calculation() {
        let judge = SufficiencyJudge::default();
        let concepts = vec![
            KgConcept {
                id: 1,
                name: "test".to_string(),
                display_value: None,
                score: 0.9,
            },
            KgConcept {
                id: 2,
                name: "test2".to_string(),
                display_value: None,
                score: 0.7,
            },
        ];
        let confidence = judge.calculate_kg_confidence(&concepts);
        assert!((confidence - 0.8).abs() < 0.001);

        let empty_confidence = judge.calculate_kg_confidence(&[]);
        assert_eq!(empty_confidence, 0.0);
    }

    #[test]
    fn test_judge_with_metrics_reports_measurements() {
        let judge = SufficiencyJudge::default();
        let results = HybridResults {
            skipped_files: vec![],
            code_results: vec![
                make_chunk("retry configuration in test file", "retry.rs", "code"),
                make_chunk("backoff settings", "config.rs", "code"),
            ],
            doc_results: vec![make_chunk("retry docs", "docs.md", "docs")],
            kg_concepts: vec![KgConcept {
                id: 1,
                name: "retry".to_string(),
                display_value: None,
                score: 0.9,
            }],
        };

        let (sufficiency, metrics) = judge.judge_with_metrics(&results, "retry configuration");
        assert!(matches!(sufficiency, Sufficiency::Sufficient(_)));
        assert_eq!(metrics.chunk_count, 3);
        assert_eq!(metrics.kg_hits, 1);
        assert!(metrics.coverage >= 0.99, "coverage: {}", metrics.coverage);
        assert!((metrics.kg_confidence - 0.9).abs() < 0.001);
        assert_eq!(metrics.diversity, 2);
    }

    #[test]
    fn test_judge_with_metrics_empty_results() {
        let judge = SufficiencyJudge::default();
        let results = HybridResults {
            skipped_files: vec![],
            code_results: vec![],
            doc_results: vec![],
            kg_concepts: vec![],
        };

        let (sufficiency, metrics) = judge.judge_with_metrics(&results, "test query");
        assert!(matches!(sufficiency, Sufficiency::Insufficient(_)));
        assert_eq!(metrics.chunk_count, 0);
        assert_eq!(metrics.kg_hits, 0);
        assert_eq!(metrics.coverage, 0.0);
        assert_eq!(metrics.kg_confidence, 0.0);
        assert_eq!(metrics.diversity, 0);
    }

    #[test]
    fn test_judge_delegates_to_judge_with_metrics() {
        // `judge` must keep making the same decisions as before #87.
        let judge = SufficiencyJudge::default();
        let results = HybridResults {
            skipped_files: vec![],
            code_results: vec![make_chunk("test", "file.rs", "code")],
            doc_results: vec![],
            kg_concepts: vec![],
        };
        assert!(matches!(
            judge.judge(&results, "test query"),
            Sufficiency::Insufficient(_)
        ));
    }
}
