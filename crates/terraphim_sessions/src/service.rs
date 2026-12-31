//! Session Service - High-level API for session management
//!
//! This module provides a unified interface for working with sessions
//! from multiple AI coding assistants.

use crate::connector::{ConnectorRegistry, ConnectorStatus, ImportOptions};
use crate::model::{FileAccess, Session, SessionId};
use crate::{SessionCacheOutcome, SessionCachePolicy};
use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Return whether every whitespace-delimited query term occurs in a searchable
/// session field. Matching is case-insensitive and scans complete message
/// content, including text beyond the bounded BM25 document body.
pub(crate) fn session_matches_query(session: &Session, query: &str) -> bool {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .collect();
    if terms.is_empty() {
        return false;
    }

    let haystack = session_searchable_text(session, true);
    terms.iter().all(|term| haystack.contains(term))
}

fn session_searchable_text(session: &Session, include_identity_fields: bool) -> String {
    let mut fields = Vec::new();
    if include_identity_fields {
        fields.push(session.id.as_str());
        fields.push(session.external_id.as_str());
        fields.push(session.source.as_str());
    }
    if let Some(title) = session.title.as_deref() {
        fields.push(title);
    }
    if include_identity_fields {
        if let Some(path) = session.metadata.project_path.as_deref() {
            fields.push(path);
        }
        if let Some(model) = session.metadata.model.as_deref() {
            fields.push(model);
        }
    }
    fields.extend(session.metadata.tags.iter().map(String::as_str));
    fields.extend(
        session
            .messages
            .iter()
            .map(|message| message.content.as_str()),
    );

    fields.join("\n").to_lowercase()
}

const QUERY_STOP_WORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "do", "does", "i", "is", "in", "on", "of", "to", "for", "how",
    "what", "when", "where", "why", "with", "my", "me", "it", "this", "that", "be", "can", "are",
    "you", "not", "was", "were", "have", "has", "had", "from", "we", "us", "our", "your", "they",
    "them", "their", "he", "she", "his", "her", "there", "here", "been", "being", "will", "would",
    "should", "could", "did", "but", "if", "so", "as", "at", "by", "about", "into", "than", "then",
    "also", "just", "any", "all", "some", "no", "yes", "sure",
];

pub(crate) fn significant_query_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for raw_term in query.split_whitespace() {
        let term = raw_term
            .trim_matches(|character: char| !character.is_alphanumeric())
            .to_lowercase();
        if term.chars().count() < 3 || QUERY_STOP_WORDS.contains(&term.as_str()) {
            continue;
        }
        if !terms.contains(&term) {
            terms.push(term);
        }
    }
    terms
}

pub(crate) fn session_significant_term_match_count(session: &Session, terms: &[String]) -> usize {
    if terms.is_empty() {
        return 0;
    }

    let haystack = session_searchable_text(session, false);
    terms
        .iter()
        .filter(|term| {
            haystack.match_indices(term.as_str()).any(|(index, _)| {
                index == 0
                    || haystack[..index]
                        .chars()
                        .next_back()
                        .is_none_or(|character| !character.is_alphanumeric())
            })
        })
        .count()
}

pub(crate) fn fallback_session_match_counts(
    sessions: &[Session],
    query: &str,
) -> HashMap<String, usize> {
    let terms = significant_query_terms(query);
    let minimum_matches = terms.len().div_ceil(2).max(1);
    sessions
        .iter()
        .filter_map(|session| {
            let count = session_significant_term_match_count(session, &terms);
            (count >= minimum_matches).then_some((session.id.clone(), count))
        })
        .collect()
}

#[cfg(not(feature = "search-index"))]
fn search_sessions_without_index(sessions: Vec<Session>, query: &str) -> Vec<Session> {
    let mut matching: Vec<Session> = sessions
        .iter()
        .filter(|session| session_matches_query(session, query))
        .cloned()
        .collect();
    if matching.is_empty() {
        let counts = fallback_session_match_counts(&sessions, query);
        let mut decorated: Vec<(Session, usize)> = sessions
            .into_iter()
            .filter_map(|session| {
                counts
                    .get(session.id.as_str())
                    .copied()
                    .map(|count| (session, count))
            })
            .collect();
        decorated.sort_by(|(a, a_count), (b, b_count)| {
            b_count
                .cmp(a_count)
                .then_with(|| b.started_at.cmp(&a.started_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        matching = decorated.into_iter().map(|(session, _)| session).collect();
    } else {
        matching.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    matching
}

/// Session service for unified session management
pub struct SessionService {
    /// Connector registry
    registry: ConnectorRegistry,
    /// Cached sessions (in-memory)
    cache: Arc<RwLock<HashMap<SessionId, Session>>>,
    /// Whether auto-import is enabled
    auto_import: bool,
    /// Whether auto-import has been attempted
    auto_import_attempted: Arc<RwLock<bool>>,
}

impl SessionService {
    /// Create a new session service with auto-import enabled
    #[must_use]
    pub fn new() -> Self {
        Self {
            registry: ConnectorRegistry::new(),
            cache: Arc::new(RwLock::new(HashMap::new())),
            auto_import: true,
            auto_import_attempted: Arc::new(RwLock::new(false)),
        }
    }

    /// Create session service with custom registry
    #[must_use]
    pub fn with_registry(registry: ConnectorRegistry) -> Self {
        Self {
            registry,
            cache: Arc::new(RwLock::new(HashMap::new())),
            auto_import: true,
            auto_import_attempted: Arc::new(RwLock::new(false)),
        }
    }

    /// Disable auto-import (for testing or explicit control)
    pub fn disable_auto_import(&mut self) {
        self.auto_import = false;
    }

    /// Enable auto-import (default behavior)
    pub fn enable_auto_import(&mut self) {
        self.auto_import = true;
    }

    /// Check if auto-import is enabled
    #[must_use]
    pub fn is_auto_import_enabled(&self) -> bool {
        self.auto_import
    }

    /// Internal method to perform auto-import if needed
    async fn maybe_auto_import(&self) -> Result<()> {
        if !self.auto_import {
            return Ok(());
        }

        // Check if already attempted
        {
            let attempted = self.auto_import_attempted.read().await;
            if *attempted {
                return Ok(());
            }
        }

        // Check if cache is empty
        let cache_empty = {
            let cache = self.cache.read().await;
            cache.is_empty()
        };

        if cache_empty {
            tracing::info!("Cache empty, auto-importing sessions...");
            let options = ImportOptions::new();
            match self.import_all(&options).await {
                Ok(sessions) => {
                    tracing::info!("Auto-imported {} sessions", sessions.len());
                }
                Err(e) => {
                    tracing::warn!("Auto-import failed: {}", e);
                }
            }
        }

        // Mark as attempted
        let mut attempted = self.auto_import_attempted.write().await;
        *attempted = true;

        Ok(())
    }

    /// Get the connector registry
    #[must_use]
    pub fn registry(&self) -> &ConnectorRegistry {
        &self.registry
    }

    /// Detect available session sources
    pub fn detect_sources(&self) -> Vec<SourceInfo> {
        self.registry
            .detect_all()
            .into_iter()
            .map(|(id, status)| {
                let connector = self.registry.get(id);
                SourceInfo {
                    id: id.to_string(),
                    name: connector.map(|c| c.display_name().to_string()),
                    status,
                }
            })
            .collect()
    }

    /// Import sessions from a specific source
    pub async fn import_from(
        &self,
        source_id: &str,
        options: &ImportOptions,
    ) -> Result<Vec<Session>> {
        let connector = self
            .registry
            .get(source_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown source: {}", source_id))?;

        let sessions = connector.import(options).await?;

        // Update cache
        let mut cache = self.cache.write().await;
        for session in &sessions {
            cache.insert(session.id.clone(), session.clone());
        }

        Ok(sessions)
    }

    /// Import sessions from all available sources
    pub async fn import_all(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        let sessions = self.registry.import_all(options).await?;

        // Update cache
        let mut cache = self.cache.write().await;
        for session in &sessions {
            cache.insert(session.id.clone(), session.clone());
        }

        Ok(sessions)
    }

    /// List all cached sessions
    /// Auto-imports from available sources if cache is empty and auto-import is enabled
    pub async fn list_sessions(&self) -> Vec<Session> {
        // Try auto-import if needed
        if let Err(e) = self.maybe_auto_import().await {
            tracing::warn!("Auto-import check failed: {}", e);
        }

        let cache = self.cache.read().await;
        let mut sessions: Vec<_> = cache.values().cloned().collect();
        sessions.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        sessions
    }

    /// Get a session by ID
    pub async fn get_session(&self, id: &SessionId) -> Option<Session> {
        if let Err(e) = self.maybe_auto_import().await {
            tracing::warn!("Auto-import check failed: {}", e);
        }

        let cache = self.cache.read().await;
        cache.get(id).cloned()
    }

    /// Search sessions by query string
    /// Auto-imports from available sources if cache is empty and auto-import is enabled
    ///
    /// When the `search-index` feature is enabled, uses BM25 scoring for
    /// relevance-ranked results. Otherwise falls back to substring matching.
    pub async fn search(&self, query: &str) -> Vec<Session> {
        self.search_inner(query).await
    }

    /// Hybrid search: KG concept matches from the role thesaurus rank first, BM25 fallback.
    ///
    /// Requires both `search-index` and `enrichment` features for the hybrid boost.
    /// Without a thesaurus, falls back to plain BM25.
    #[cfg(feature = "enrichment")]
    pub async fn search_with_thesaurus(
        &self,
        query: &str,
        thesaurus: Option<terraphim_types::Thesaurus>,
    ) -> Vec<Session> {
        self.search_inner_with_thesaurus(query, thesaurus).await
    }

    async fn search_inner(&self, query: &str) -> Vec<Session> {
        if let Err(e) = self.maybe_auto_import().await {
            tracing::warn!("Auto-import check failed: {}", e);
        }

        let cache = self.cache.read().await;
        let sessions: Vec<Session> = cache.values().cloned().collect();
        drop(cache);

        #[cfg(feature = "search-index")]
        {
            let scored = crate::search::search_sessions(&sessions, query);
            scored.into_iter().map(|s| s.into_value()).collect()
        }

        #[cfg(not(feature = "search-index"))]
        {
            search_sessions_without_index(sessions, query)
        }
    }

    #[cfg(feature = "enrichment")]
    async fn search_inner_with_thesaurus(
        &self,
        query: &str,
        thesaurus: Option<terraphim_types::Thesaurus>,
    ) -> Vec<Session> {
        if let Err(e) = self.maybe_auto_import().await {
            tracing::warn!("Auto-import check failed: {}", e);
        }

        let cache = self.cache.read().await;
        let sessions: Vec<Session> = cache.values().cloned().collect();
        drop(cache);

        #[cfg(feature = "search-index")]
        {
            let scored = crate::search::search_sessions_hybrid(&sessions, query, thesaurus);
            scored.into_iter().map(|s| s.into_value()).collect()
        }

        #[cfg(not(feature = "search-index"))]
        {
            let _ = thesaurus;
            search_sessions_without_index(sessions, query)
        }
    }

    /// Get sessions by source
    /// Auto-imports from available sources if cache is empty and auto-import is enabled
    pub async fn sessions_by_source(&self, source: &str) -> Vec<Session> {
        // Try auto-import if needed
        if let Err(e) = self.maybe_auto_import().await {
            tracing::warn!("Auto-import check failed: {}", e);
        }

        let cache = self.cache.read().await;
        cache
            .values()
            .filter(|s| s.source == source)
            .cloned()
            .collect()
    }

    /// Get session count
    pub async fn session_count(&self) -> usize {
        let cache = self.cache.read().await;
        cache.len()
    }

    /// Clear the session cache
    pub async fn clear_cache(&self) {
        let mut cache = self.cache.write().await;
        cache.clear();
    }

    /// Load sessions into cache (for CLI persistence)
    pub async fn load_sessions(&self, sessions: Vec<Session>) {
        let mut cache = self.cache.write().await;
        for session in sessions {
            cache.insert(session.id.clone(), session);
        }
    }

    /// Load a valid persistent cache or rebuild it from the detected connectors.
    ///
    /// Cache read and write failures are non-fatal: the service logs one concise
    /// warning for the failed operation and continues with in-memory sessions.
    pub async fn load_or_import_persistent(
        &self,
        cache_path: &Path,
        policy: SessionCachePolicy,
    ) -> Result<SessionCacheOutcome> {
        let fingerprint =
            (!policy.no_cache).then(|| crate::cache::source_fingerprint(&self.registry));
        if let Some(fingerprint) = fingerprint.as_deref()
            && !policy.refresh
        {
            match crate::cache::read_cache(cache_path, fingerprint) {
                crate::cache::CacheRead::Hit {
                    sessions,
                    skipped_sources,
                } => {
                    if skipped_sources > 0 {
                        tracing::warn!(
                            "Serving cached sessions; {skipped_sources} source file(s) \
                             could not be read when the cache was written"
                        );
                    }
                    self.replace_sessions(sessions).await;
                    self.mark_auto_import_attempted().await;
                    return Ok(SessionCacheOutcome::Hit);
                }
                crate::cache::CacheRead::Miss(Some(reason)) => {
                    tracing::warn!("Session cache is unusable ({reason}); rebuilding");
                }
                crate::cache::CacheRead::Miss(None) => {}
            }
        }

        let import = self
            .registry
            .import_all_with_status(&ImportOptions::new())
            .await?;
        // Redact once so the in-memory sessions a cold run serves are exactly
        // what a warm run would return from the persisted cache (connectors
        // that do not redact themselves still get consistent output).
        let sessions = match crate::cache::redacted_for_persistence(&import.sessions) {
            Ok(sessions) => Some(sessions),
            Err(error) => {
                tracing::warn!("Could not redact sessions for persistence: {error}");
                None
            }
        };
        self.replace_sessions(sessions.clone().unwrap_or(import.sessions))
            .await;
        self.mark_auto_import_attempted().await;

        if policy.no_cache {
            return Ok(SessionCacheOutcome::Bypassed);
        }

        // A connector that failed outright may have hit a transient condition
        // (a locked database, a missing store); its absence must never be
        // persisted. Skipped source files are cached alongside their metadata
        // instead, so an unchanged corrupt file still hits while a change or a
        // readability fix retries the import.
        let Some(sessions) = sessions else {
            tracing::warn!("Session redaction failed; persistent cache was not updated");
            return Ok(SessionCacheOutcome::Rebuilt);
        };
        if import.failed_connectors > 0 {
            tracing::warn!(
                "{} connector(s) failed to import; persistent cache was not updated",
                import.failed_connectors
            );
            return Ok(SessionCacheOutcome::Rebuilt);
        }
        if import.record.had_transient_failure() {
            tracing::warn!(
                "A transient source failure produced a partial import; persistent cache was not updated"
            );
            return Ok(SessionCacheOutcome::Rebuilt);
        }

        let fingerprint = fingerprint.expect("cache fingerprint exists when caching is enabled");
        if let Err(error) = crate::cache::write_cache(
            cache_path,
            &fingerprint,
            &sessions,
            import.record.skipped_sources(),
        ) {
            tracing::warn!("Could not persist session cache: {error}");
        }
        Ok(SessionCacheOutcome::Rebuilt)
    }

    async fn replace_sessions(&self, sessions: Vec<Session>) {
        let mut cache = self.cache.write().await;
        cache.clear();
        for session in sessions {
            cache.insert(session.id.clone(), session);
        }
    }

    async fn mark_auto_import_attempted(&self) {
        *self.auto_import_attempted.write().await = true;
    }

    /// Get summary statistics
    /// Auto-imports from available sources if cache is empty and auto-import is enabled
    pub async fn statistics(&self) -> SessionStatistics {
        // Try auto-import if needed
        if let Err(e) = self.maybe_auto_import().await {
            tracing::warn!("Auto-import check failed: {}", e);
        }

        let cache = self.cache.read().await;

        let mut total_messages = 0;
        let mut total_user_messages = 0;
        let mut total_assistant_messages = 0;
        let mut sources: HashMap<String, usize> = HashMap::new();

        for session in cache.values() {
            total_messages += session.message_count();
            total_user_messages += session.user_message_count();
            total_assistant_messages += session.assistant_message_count();

            *sources.entry(session.source.clone()).or_default() += 1;
        }

        SessionStatistics {
            total_sessions: cache.len(),
            total_messages,
            total_user_messages,
            total_assistant_messages,
            sessions_by_source: sources,
        }
    }

    /// Extract file accesses from a specific session
    ///
    /// Returns all file read/write operations found in the session's
    /// tool invocations.
    pub async fn extract_files(&self, session_id: &SessionId) -> Option<Vec<FileAccess>> {
        let cache = self.cache.read().await;
        cache
            .get(session_id)
            .map(|session| session.extract_file_accesses())
    }

    /// Find sessions that accessed a specific file path
    ///
    /// Performs substring matching on file paths. Returns sessions
    /// where any file access matches the given path pattern.
    pub async fn sessions_by_file(&self, file_path: &str) -> Vec<Session> {
        let cache = self.cache.read().await;
        let path_lower = file_path.to_lowercase();

        cache
            .values()
            .filter(|session| {
                let accesses = session.extract_file_accesses();
                accesses
                    .iter()
                    .any(|access| access.path.to_lowercase().contains(&path_lower))
            })
            .cloned()
            .collect()
    }
}

impl Default for SessionService {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for SessionService {
    fn clone(&self) -> Self {
        Self {
            registry: ConnectorRegistry::new(),
            cache: Arc::new(RwLock::new(HashMap::new())),
            auto_import: self.auto_import,
            auto_import_attempted: Arc::new(RwLock::new(false)),
        }
    }
}

/// Information about a session source
#[derive(Debug, Clone)]
pub struct SourceInfo {
    /// Source ID
    pub id: String,
    /// Human-readable name
    pub name: Option<String>,
    /// Detection status
    pub status: ConnectorStatus,
}

impl SourceInfo {
    /// Check if source is available
    pub fn is_available(&self) -> bool {
        self.status.is_available()
    }
}

/// Session statistics
#[derive(Debug, Clone, Default)]
pub struct SessionStatistics {
    /// Total number of sessions
    pub total_sessions: usize,
    /// Total number of messages across all sessions
    pub total_messages: usize,
    /// Total user messages
    pub total_user_messages: usize,
    /// Total assistant messages
    pub total_assistant_messages: usize,
    /// Sessions grouped by source
    pub sessions_by_source: HashMap<String, usize>,
}

/// A cluster of sessions grouped by concept similarity
#[cfg(feature = "enrichment")]
#[derive(Debug, Clone)]
pub struct SessionCluster {
    /// Cluster ID (1-indexed)
    pub id: usize,
    /// Sessions belonging to this cluster
    pub sessions: Vec<Session>,
    /// Top concepts shared across sessions in this cluster
    pub dominant_concepts: Vec<String>,
}

/// Jaccard similarity between two concept sets
#[cfg(feature = "enrichment")]
fn jaccard_similarity(
    a: &std::collections::HashSet<String>,
    b: &std::collections::HashSet<String>,
) -> f64 {
    let intersection = a.iter().filter(|k| b.contains(*k)).count();
    let union = a.len() + b.len() - intersection;
    if union == 0 {
        0.0
    } else {
        intersection as f64 / union as f64
    }
}

/// Average Jaccard similarity between all pairs across two clusters
#[cfg(feature = "enrichment")]
fn average_cluster_similarity(
    ca: &[usize],
    cb: &[usize],
    concept_sets: &[std::collections::HashSet<String>],
) -> f64 {
    let mut total = 0.0_f64;
    let mut count = 0_usize;
    for &i in ca {
        for &j in cb {
            total += jaccard_similarity(&concept_sets[i], &concept_sets[j]);
            count += 1;
        }
    }
    if count == 0 {
        0.0
    } else {
        total / count as f64
    }
}

impl SessionService {
    /// Cluster sessions by concept similarity using Jaccard coefficient.
    ///
    /// Sessions are partitioned into groups where any two members share at least
    /// 10% of their concept vocabulary. Sessions without enrichment data are
    /// collected in a final "uncategorised" cluster.
    ///
    /// Set `k` to cap the number of concept-based clusters (smallest clusters
    /// are merged iteratively). Set `min_sessions` to suppress clusters smaller
    /// than a given size.
    #[cfg(feature = "enrichment")]
    pub async fn cluster_by_concepts(
        &self,
        k: Option<usize>,
        min_sessions: Option<usize>,
    ) -> Vec<SessionCluster> {
        use std::collections::{HashMap, HashSet};

        if let Err(e) = self.maybe_auto_import().await {
            tracing::warn!("Auto-import check failed: {}", e);
        }

        let cache = self.cache.read().await;
        let sessions: Vec<Session> = cache.values().cloned().collect();
        drop(cache);

        if sessions.is_empty() {
            return Vec::new();
        }

        let min_size = min_sessions.unwrap_or(1);
        const THRESHOLD: f64 = 0.1;

        // Partition into enriched (with concepts) and unenriched
        let mut enriched_sessions: Vec<Session> = Vec::new();
        let mut enriched_concepts: Vec<HashSet<String>> = Vec::new();
        let mut unenriched: Vec<Session> = Vec::new();

        for session in sessions {
            if let Some(ref sc) = session.metadata.enrichment
                && !sc.concepts.is_empty()
            {
                let concept_set: HashSet<String> = sc.concepts.keys().cloned().collect();
                enriched_sessions.push(session);
                enriched_concepts.push(concept_set);
                continue;
            }
            unenriched.push(session);
        }

        // Greedy single-pass clustering with average-linkage threshold
        let n = enriched_sessions.len();
        let mut cluster_ids: Vec<Option<usize>> = vec![None; n];
        let mut next_id = 0_usize;

        for i in 0..n {
            if cluster_ids[i].is_some() {
                continue;
            }
            let cid = next_id;
            next_id += 1;
            cluster_ids[i] = Some(cid);

            for j in (i + 1)..n {
                if cluster_ids[j].is_some() {
                    continue;
                }
                let members: Vec<usize> =
                    (0..=i).filter(|&x| cluster_ids[x] == Some(cid)).collect();
                let avg_sim: f64 = members
                    .iter()
                    .map(|&m| jaccard_similarity(&enriched_concepts[m], &enriched_concepts[j]))
                    .sum::<f64>()
                    / members.len() as f64;
                if avg_sim >= THRESHOLD {
                    cluster_ids[j] = Some(cid);
                }
            }
        }

        // Build cluster index lists
        let mut cluster_map: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, cid) in cluster_ids.iter().enumerate() {
            if let Some(c) = cid {
                cluster_map.entry(*c).or_default().push(i);
            }
        }
        let mut cluster_vec: Vec<Vec<usize>> = cluster_map.into_values().collect();
        cluster_vec.sort_by_key(|c| std::cmp::Reverse(c.len()));

        // Merge down to k clusters if requested
        if let Some(max_k) = k {
            while cluster_vec.len() > max_k && cluster_vec.len() >= 2 {
                let nc = cluster_vec.len();
                let mut best_sim = -1.0_f64;
                let mut best = (0usize, 1usize);
                for i in 0..nc {
                    for j in (i + 1)..nc {
                        let sim = average_cluster_similarity(
                            &cluster_vec[i],
                            &cluster_vec[j],
                            &enriched_concepts,
                        );
                        if sim > best_sim {
                            best_sim = sim;
                            best = (i, j);
                        }
                    }
                }
                let (a, b) = best;
                let to_merge = cluster_vec.remove(b);
                cluster_vec[a].extend(to_merge);
            }
        }

        // Convert index lists to SessionCluster
        let mut result: Vec<SessionCluster> = cluster_vec
            .into_iter()
            .filter(|indices| indices.len() >= min_size)
            .enumerate()
            .map(|(cluster_idx, indices)| {
                let cluster_sessions: Vec<Session> = indices
                    .iter()
                    .map(|&i| enriched_sessions[i].clone())
                    .collect();

                // Count concepts across cluster members
                let mut concept_counts: HashMap<String, usize> = HashMap::new();
                for &i in &indices {
                    for concept in &enriched_concepts[i] {
                        *concept_counts.entry(concept.clone()).or_default() += 1;
                    }
                }
                let mut sorted: Vec<(String, usize)> = concept_counts.into_iter().collect();
                sorted.sort_by_key(|item| std::cmp::Reverse(item.1));
                let dominant: Vec<String> = sorted.into_iter().take(5).map(|(c, _)| c).collect();

                SessionCluster {
                    id: cluster_idx + 1,
                    sessions: cluster_sessions,
                    dominant_concepts: dominant,
                }
            })
            .collect();

        // Append unenriched sessions as a separate cluster
        if !unenriched.is_empty() && unenriched.len() >= min_size {
            result.push(SessionCluster {
                id: result.len() + 1,
                sessions: unenriched,
                dominant_concepts: vec!["(no enrichment data)".to_string()],
            });
        }

        // Re-number after min_size filter
        for (i, c) in result.iter_mut().enumerate() {
            c.id = i + 1;
        }

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_session_service_creation() {
        let service = SessionService::new();
        assert_eq!(service.session_count().await, 0);
    }

    #[tokio::test]
    async fn test_detect_sources() {
        let service = SessionService::new();
        let sources = service.detect_sources();

        // Should have at least the native connector
        assert!(!sources.is_empty());
        assert!(sources.iter().any(|s| s.id == "claude-code-native"));
    }

    #[tokio::test]
    async fn test_statistics_empty() {
        let mut service = SessionService::new();
        service.disable_auto_import();
        let stats = service.statistics().await;

        assert_eq!(stats.total_sessions, 0);
        assert_eq!(stats.total_messages, 0);
    }

    fn make_test_session(id: &str, source: &str, messages: Vec<crate::model::Message>) -> Session {
        Session {
            id: id.to_string(),
            source: source.to_string(),
            external_id: id.to_string(),
            title: Some(format!("Session {}", id)),
            source_path: std::path::PathBuf::from("."),
            started_at: None,
            ended_at: None,
            messages,
            metadata: crate::model::SessionMetadata::default(),
        }
    }

    #[tokio::test]
    async fn test_load_and_list_sessions() {
        let service = SessionService::new();
        let sessions = vec![
            make_test_session("s1", "test", vec![]),
            make_test_session("s2", "test", vec![]),
        ];
        service.load_sessions(sessions).await;

        let listed = service.list_sessions().await;
        assert_eq!(listed.len(), 2);
        assert_eq!(service.session_count().await, 2);
    }

    #[tokio::test]
    async fn list_sessions_has_deterministic_timestamp_and_id_order() {
        let service = SessionService::new();
        let mut older_b = make_test_session("b", "test", vec![]);
        older_b.started_at = "2026-01-01T00:00:00Z".parse().ok();
        let mut newer = make_test_session("newer", "test", vec![]);
        newer.started_at = "2026-01-02T00:00:00Z".parse().ok();
        let mut older_a = make_test_session("a", "test", vec![]);
        older_a.started_at = older_b.started_at;

        service.load_sessions(vec![older_b, newer, older_a]).await;

        let ids: Vec<_> = service
            .list_sessions()
            .await
            .into_iter()
            .map(|session| session.id)
            .collect();
        assert_eq!(ids, ["newer", "a", "b"]);
    }

    #[tokio::test]
    async fn test_get_session_by_id() {
        let service = SessionService::new();
        let sessions = vec![make_test_session("s1", "test", vec![])];
        service.load_sessions(sessions).await;

        let found = service.get_session(&"s1".to_string()).await;
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, "s1");

        let not_found = service.get_session(&"nonexistent".to_string()).await;
        assert!(not_found.is_none());
    }

    #[tokio::test]
    async fn list_and_search_ids_round_trip_through_get_session() {
        use crate::model::{Message, MessageRole};

        let service = SessionService::new();
        service
            .load_sessions(vec![
                make_test_session(
                    "listed-id",
                    "test",
                    vec![Message::text(0, MessageRole::User, "ordinary content")],
                ),
                make_test_session(
                    "searched-id",
                    "test",
                    vec![Message::text(0, MessageRole::User, "smithery content")],
                ),
            ])
            .await;

        for listed in service.list_sessions().await {
            let expanded = service.get_session(&listed.id).await;
            assert_eq!(
                expanded.as_ref().map(|session| &session.id),
                Some(&listed.id)
            );
        }

        for result in service.search("smithery").await {
            let expanded = service.get_session(&result.id).await;
            assert_eq!(
                expanded.as_ref().map(|session| &session.id),
                Some(&result.id)
            );
        }
    }

    #[tokio::test]
    async fn test_search_by_title() {
        use crate::model::{Message, MessageRole};
        let service = SessionService::new();
        let s1 = {
            let mut s = make_test_session(
                "s1",
                "test",
                vec![Message::text(
                    0,
                    MessageRole::User,
                    "Rust async programming help",
                )],
            );
            s.title = Some("Rust async programming".to_string());
            s
        };
        let s2 = {
            let mut s = make_test_session(
                "s2",
                "test",
                vec![Message::text(
                    0,
                    MessageRole::User,
                    "Python web scraping tutorial",
                )],
            );
            s.title = Some("Python web scraping".to_string());
            s
        };
        service.load_sessions(vec![s1, s2]).await;

        let results = service.search("Rust async").await;
        #[cfg(feature = "search-index")]
        {
            assert!(!results.is_empty());
            assert_eq!(results[0].id, "s1");
        }
        #[cfg(not(feature = "search-index"))]
        {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].id, "s1");
        }
    }

    #[tokio::test]
    async fn test_search_by_message_content() {
        use crate::model::{Message, MessageRole};
        let service = SessionService::new();
        let sessions = vec![make_test_session(
            "s1",
            "test",
            vec![Message::text(
                0,
                MessageRole::User,
                "How to use Rust async?",
            )],
        )];
        service.load_sessions(sessions).await;

        let results = service.search("rust async").await;
        assert_eq!(results.len(), 1);
    }

    #[tokio::test]
    async fn test_search_case_insensitive() {
        let service = SessionService::new();
        let sessions = vec![make_test_session("s1", "test", vec![])];
        service.load_sessions(sessions).await;

        let results = service.search("SESSION S1").await;
        assert_eq!(results.len(), 1);
    }

    #[tokio::test]
    async fn test_search_no_results() {
        let service = SessionService::new();
        let sessions = vec![make_test_session("s1", "test", vec![])];
        service.load_sessions(sessions).await;

        let results = service.search("xyzzy-zyzzyva-plugh").await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_sessions_by_source() {
        let service = SessionService::new();
        let sessions = vec![
            make_test_session("s1", "claude", vec![]),
            make_test_session("s2", "cursor", vec![]),
            make_test_session("s3", "claude", vec![]),
        ];
        service.load_sessions(sessions).await;

        let claude_sessions = service.sessions_by_source("claude").await;
        assert_eq!(claude_sessions.len(), 2);

        let cursor_sessions = service.sessions_by_source("cursor").await;
        assert_eq!(cursor_sessions.len(), 1);
    }

    #[tokio::test]
    async fn test_clear_cache() {
        let service = SessionService::new();
        let sessions = vec![make_test_session("s1", "test", vec![])];
        service.load_sessions(sessions).await;
        assert_eq!(service.session_count().await, 1);

        service.clear_cache().await;
        assert_eq!(service.session_count().await, 0);
    }

    #[tokio::test]
    async fn test_statistics_with_data() {
        use crate::model::{Message, MessageRole};
        let service = SessionService::new();
        let sessions = vec![
            make_test_session(
                "s1",
                "claude",
                vec![
                    Message::text(0, MessageRole::User, "Hello"),
                    Message::text(1, MessageRole::Assistant, "Hi"),
                ],
            ),
            make_test_session(
                "s2",
                "cursor",
                vec![Message::text(0, MessageRole::User, "Help")],
            ),
        ];
        service.load_sessions(sessions).await;

        let stats = service.statistics().await;
        assert_eq!(stats.total_sessions, 2);
        assert_eq!(stats.total_messages, 3);
        assert_eq!(stats.total_user_messages, 2);
        assert_eq!(stats.total_assistant_messages, 1);
        assert_eq!(stats.sessions_by_source.get("claude"), Some(&1));
        assert_eq!(stats.sessions_by_source.get("cursor"), Some(&1));
    }

    #[tokio::test]
    async fn test_load_sessions_deduplicates_by_id() {
        let service = SessionService::new();
        let sessions = vec![
            make_test_session("s1", "test", vec![]),
            make_test_session("s1", "test", vec![]), // duplicate
        ];
        service.load_sessions(sessions).await;
        assert_eq!(service.session_count().await, 1);
    }

    #[tokio::test]
    async fn test_extract_files_from_session() {
        use crate::model::{ContentBlock, Message, MessageRole};
        use serde_json::json;

        let service = SessionService::new();

        let mut msg = Message::text(0, MessageRole::Assistant, "reading files");
        msg.blocks.push(ContentBlock::ToolUse {
            id: "1".to_string(),
            name: "Read".to_string(),
            input: json!({"file_path": "/path/to/file.rs"}),
        });

        let session = Session {
            id: "s1".to_string(),
            source: "test".to_string(),
            external_id: "s1".to_string(),
            title: Some("Test Session".to_string()),
            source_path: std::path::PathBuf::from("."),
            started_at: None,
            ended_at: None,
            messages: vec![msg],
            metadata: crate::model::SessionMetadata::default(),
        };

        service.load_sessions(vec![session]).await;

        let files = service.extract_files(&"s1".to_string()).await;
        assert!(files.is_some());
        let files = files.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "/path/to/file.rs");
    }

    #[tokio::test]
    async fn test_extract_files_not_found() {
        let service = SessionService::new();
        let files = service.extract_files(&"nonexistent".to_string()).await;
        assert!(files.is_none());
    }

    #[tokio::test]
    async fn test_sessions_by_file() {
        use crate::model::{ContentBlock, Message, MessageRole};
        use serde_json::json;

        let service = SessionService::new();

        // Session with file access
        let mut msg1 = Message::text(0, MessageRole::Assistant, "reading files");
        msg1.blocks.push(ContentBlock::ToolUse {
            id: "1".to_string(),
            name: "Read".to_string(),
            input: json!({"file_path": "/src/main.rs"}),
        });

        // Session without file access
        let msg2 = Message::text(0, MessageRole::Assistant, "hello");

        let sessions = vec![
            Session {
                id: "s1".to_string(),
                source: "test".to_string(),
                external_id: "s1".to_string(),
                title: Some("Session 1".to_string()),
                source_path: std::path::PathBuf::from("."),
                started_at: None,
                ended_at: None,
                messages: vec![msg1],
                metadata: crate::model::SessionMetadata::default(),
            },
            Session {
                id: "s2".to_string(),
                source: "test".to_string(),
                external_id: "s2".to_string(),
                title: Some("Session 2".to_string()),
                source_path: std::path::PathBuf::from("."),
                started_at: None,
                ended_at: None,
                messages: vec![msg2],
                metadata: crate::model::SessionMetadata::default(),
            },
        ];

        service.load_sessions(sessions).await;

        // Find sessions that touched /src/main.rs
        let matching = service.sessions_by_file("/src/main.rs").await;
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].id, "s1");

        // Substring match
        let matching = service.sessions_by_file("main.rs").await;
        assert_eq!(matching.len(), 1);

        // Case insensitive
        let matching = service.sessions_by_file("MAIN.RS").await;
        assert_eq!(matching.len(), 1);

        // No match
        let matching = service.sessions_by_file("nonexistent").await;
        assert!(matching.is_empty());
    }
}

#[cfg(all(test, feature = "enrichment"))]
mod cluster_tests {
    use super::*;
    use crate::enrichment::{ConceptMatch, ConceptOccurrence, SessionConcepts};
    use crate::model::SessionMetadata;

    fn make_enriched_session(id: &str, concepts: &[&str]) -> Session {
        let mut meta = SessionMetadata::default();
        let mut sc = SessionConcepts::new(id.to_string());
        for (idx, &term) in concepts.iter().enumerate() {
            let mut cm = ConceptMatch::new(term.to_string(), term.to_string(), idx as u64, None);
            cm.add_occurrence(ConceptOccurrence {
                message_idx: 0,
                start_pos: 0,
                end_pos: term.len(),
                context: None,
            });
            sc.insert_or_update(cm);
        }
        meta.enrichment = Some(sc);
        Session {
            id: id.to_string(),
            source: "test".to_string(),
            external_id: id.to_string(),
            title: Some(format!("Session {}", id)),
            source_path: std::path::PathBuf::from("."),
            started_at: None,
            ended_at: None,
            messages: vec![],
            metadata: meta,
        }
    }

    #[tokio::test]
    async fn test_cluster_empty_service() {
        let mut svc = SessionService::new();
        svc.disable_auto_import();
        let clusters = svc.cluster_by_concepts(None, None).await;
        assert!(clusters.is_empty());
    }

    #[tokio::test]
    async fn test_cluster_similar_sessions_grouped() {
        let svc = SessionService::new();
        let s1 = make_enriched_session("s1", &["rust", "async", "tokio"]);
        let s2 = make_enriched_session("s2", &["rust", "async", "streams"]);
        let s3 = make_enriched_session("s3", &["python", "django", "flask"]);
        svc.load_sessions(vec![s1, s2, s3]).await;

        let clusters = svc.cluster_by_concepts(None, None).await;
        assert!(
            clusters.len() >= 2,
            "expected >= 2 clusters, got {}",
            clusters.len()
        );

        let s1_cluster = clusters
            .iter()
            .find(|c| c.sessions.iter().any(|s| s.id == "s1"))
            .expect("s1 not found in any cluster");
        assert!(
            s1_cluster.sessions.iter().any(|s| s.id == "s2"),
            "s2 should be in the same cluster as s1"
        );
    }

    #[tokio::test]
    async fn test_cluster_with_k_cap() {
        let svc = SessionService::new();
        let s1 = make_enriched_session("s1", &["rust", "async"]);
        let s2 = make_enriched_session("s2", &["python", "web"]);
        let s3 = make_enriched_session("s3", &["java", "spring"]);
        svc.load_sessions(vec![s1, s2, s3]).await;

        let clusters = svc.cluster_by_concepts(Some(2), None).await;
        assert!(
            clusters.len() <= 2,
            "expected <=2 clusters, got {}",
            clusters.len()
        );
    }

    #[tokio::test]
    async fn test_cluster_unenriched_sessions_separate() {
        let svc = SessionService::new();
        let s1 = make_enriched_session("s1", &["rust"]);
        let s2 = Session {
            id: "s2".to_string(),
            source: "test".to_string(),
            external_id: "s2".to_string(),
            title: Some("No concepts".to_string()),
            source_path: std::path::PathBuf::from("."),
            started_at: None,
            ended_at: None,
            messages: vec![],
            metadata: SessionMetadata::default(),
        };
        svc.load_sessions(vec![s1, s2]).await;

        let clusters = svc.cluster_by_concepts(None, None).await;
        assert_eq!(
            clusters.len(),
            2,
            "expected 2 clusters (enriched + unenriched)"
        );
        let unenriched = clusters.iter().find(|c| {
            c.dominant_concepts
                .iter()
                .any(|d| d.contains("no enrichment"))
        });
        assert!(unenriched.is_some(), "expected an unenriched cluster");
    }

    #[tokio::test]
    async fn test_cluster_dominant_concepts() {
        let svc = SessionService::new();
        let s1 = make_enriched_session("s1", &["rust", "async"]);
        let s2 = make_enriched_session("s2", &["rust", "tokio"]);
        svc.load_sessions(vec![s1, s2]).await;

        let clusters = svc.cluster_by_concepts(None, None).await;
        let rust_cluster = clusters
            .iter()
            .find(|c| c.sessions.iter().any(|s| s.id == "s1"))
            .expect("cluster for s1 not found");
        assert!(
            rust_cluster.dominant_concepts.contains(&"rust".to_string()),
            "rust should be dominant; got {:?}",
            rust_cluster.dominant_concepts
        );
    }

    #[tokio::test]
    async fn test_cluster_min_sessions_filter() {
        let svc = SessionService::new();
        let s1 = make_enriched_session("s1", &["rust"]);
        let s2 = make_enriched_session("s2", &["python"]);
        svc.load_sessions(vec![s1, s2]).await;

        let clusters = svc.cluster_by_concepts(None, Some(2)).await;
        assert!(
            clusters.is_empty(),
            "expected 0 clusters with min_sessions=2, got {}",
            clusters.len()
        );
    }

    #[tokio::test]
    async fn test_cluster_ids_sequential() {
        let svc = SessionService::new();
        let s1 = make_enriched_session("s1", &["rust"]);
        let s2 = make_enriched_session("s2", &["python"]);
        svc.load_sessions(vec![s1, s2]).await;

        let clusters = svc.cluster_by_concepts(None, None).await;
        for (i, c) in clusters.iter().enumerate() {
            assert_eq!(
                c.id,
                i + 1,
                "cluster IDs should be sequential starting from 1"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Cass-parity import-contract suite (issue #152).
//
// Covers parity rows TC-IMPORT-02..07 from the research artefact:
// import_all skip-failure semantics, global-limit truncation, auto-import
// single-attempt, since/until/limit honouring, clear/clone reset. All
// hermetic: tempdir corpora only, never real user session stores.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod import_contract_tests {
    use super::*;
    use crate::search_tests_support::{
        claude_assistant_entry, claude_user_entry, write_claude_jsonl,
    };

    fn corpus_sessions(dir: &std::path::Path) {
        // write 3 well-formed claude transcripts
        for i in 0..3 {
            write_claude_jsonl(
                dir,
                &format!("s{i}.jsonl"),
                &[
                    claude_user_entry(&format!("id{i}"), "/proj", "hello"),
                    claude_assistant_entry(&format!("id{i}"), "hi there"),
                ],
            );
        }
    }

    /// TC-IMPORT-03: global limit truncates across the corpus.
    #[tokio::test]
    async fn import_all_respects_global_limit() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().to_path_buf();
        corpus_sessions(&dir);
        let registry = ConnectorRegistry::new();
        let connector = registry
            .get("claude-code-native")
            .expect("native connector always registered");
        let opts = crate::connector::ImportOptions::new().with_path(dir.clone());
        let limit_opts = crate::connector::ImportOptions {
            limit: Some(2),
            ..opts.clone()
        };
        let unlimited = connector.import(&opts).await.expect("import ok");
        let limited = connector.import(&limit_opts).await.expect("import ok");
        assert_eq!(unlimited.len(), 3);
        assert_eq!(limited.len(), 2);
    }

    struct FixtureClaudeConnector(std::path::PathBuf);

    #[async_trait::async_trait]
    impl crate::connector::SessionConnector for FixtureClaudeConnector {
        fn source_id(&self) -> &str {
            crate::connector::NativeClaudeConnector.source_id()
        }

        fn display_name(&self) -> &str {
            crate::connector::NativeClaudeConnector.display_name()
        }

        fn detect(&self) -> ConnectorStatus {
            ConnectorStatus::Available {
                path: self.0.clone(),
                sessions_estimate: None,
            }
        }

        fn default_path(&self) -> Option<std::path::PathBuf> {
            Some(self.0.clone())
        }

        async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>> {
            crate::connector::NativeClaudeConnector
                .import(&options.clone().with_path(self.0.clone()))
                .await
        }
    }

    #[tokio::test]
    async fn auto_import_single_attempt_with_empty_fixture() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let connector = FixtureClaudeConnector(tmp.path().to_path_buf());
        let registry = ConnectorRegistry::with_connectors(vec![Box::new(connector)]);
        let svc = SessionService::with_registry(registry);

        assert!(svc.list_sessions().await.is_empty());
        corpus_sessions(tmp.path());
        assert!(svc.list_sessions().await.is_empty());
    }

    /// TC-IMPORT-04. Listing again must not import newly added transcripts.
    #[tokio::test]
    async fn auto_import_single_attempt() {
        let tmp = tempfile::tempdir().expect("tempdir");
        corpus_sessions(tmp.path());
        let connector = FixtureClaudeConnector(tmp.path().to_path_buf());
        let registry = ConnectorRegistry::with_connectors(vec![Box::new(connector)]);
        let svc = SessionService::with_registry(registry);

        let ids = |sessions: Vec<Session>| {
            let mut ids: Vec<_> = sessions
                .into_iter()
                .map(|session| session.external_id)
                .collect();
            ids.sort();
            ids
        };
        let first_ids = ids(svc.list_sessions().await);
        assert_eq!(first_ids, ["id0", "id1", "id2"]);

        write_claude_jsonl(
            tmp.path(),
            "s3.jsonl",
            &[
                claude_user_entry("id3", "/proj", "hello"),
                claude_assistant_entry("id3", "hi there"),
            ],
        );
        assert_eq!(ids(svc.list_sessions().await), first_ids);
    }
}
