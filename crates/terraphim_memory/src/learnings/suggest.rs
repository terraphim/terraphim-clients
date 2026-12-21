use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use terraphim_types::shared_learning::SuggestionStatus;

use crate::shared_learning::{SharedLearning, SharedLearningStore};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuggestionMetricsEntry {
    pub id: String,
    pub status: SuggestionStatus,
    pub confidence: f64,
    pub timestamp: DateTime<Utc>,
    pub title: String,
}

#[derive(Debug, Clone, Default)]
pub struct SuggestionMetricsSummary {
    pub total: usize,
    pub approved: usize,
    pub rejected: usize,
    pub pending: usize,
    pub approval_rate: f64,
}

pub struct SuggestionMetrics {
    pub metrics_path: PathBuf,
}

impl SuggestionMetrics {
    pub fn new(metrics_path: PathBuf) -> Self {
        Self { metrics_path }
    }

    pub fn default_path() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".terraphim")
            .join("suggestion-metrics.jsonl")
    }

    pub fn append(&self, entry: SuggestionMetricsEntry) -> std::io::Result<()> {
        if let Some(parent) = self.metrics_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.metrics_path)?;
        let mut line = serde_json::to_string(&entry)?;
        line.push('\n');
        file.write_all(line.as_bytes())
    }

    pub fn read_recent(&self, limit: usize) -> std::io::Result<Vec<SuggestionMetricsEntry>> {
        if !self.metrics_path.exists() {
            return Ok(Vec::new());
        }
        let file = File::open(&self.metrics_path)?;
        let reader = BufReader::new(file);
        let mut entries = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if let Ok(entry) = serde_json::from_str::<SuggestionMetricsEntry>(&line) {
                entries.push(entry);
            }
        }

        let skip = entries.len().saturating_sub(limit);
        Ok(entries.into_iter().skip(skip).collect())
    }

    pub fn summary(&self) -> std::io::Result<SuggestionMetricsSummary> {
        let all = self.read_recent(usize::MAX)?;
        let mut s = SuggestionMetricsSummary {
            total: all.len(),
            ..Default::default()
        };
        for entry in &all {
            match entry.status {
                SuggestionStatus::Approved => s.approved += 1,
                SuggestionStatus::Rejected => s.rejected += 1,
                SuggestionStatus::Pending => s.pending += 1,
            }
        }
        let decided = s.approved + s.rejected;
        s.approval_rate = if decided > 0 {
            s.approved as f64 / decided as f64
        } else {
            0.0
        };
        Ok(s)
    }
}

/// Approve a pending suggestion and record the decision in `metrics`, as
/// `terraphim-agent suggest approve` does.
///
/// # Errors
/// Store errors (for example an unknown ID) and metrics write failures.
pub async fn approve(
    store: &SharedLearningStore,
    metrics: &SuggestionMetrics,
    id: &str,
) -> anyhow::Result<SharedLearning> {
    store
        .approve(id)
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    record_decision(store, metrics, id, SuggestionStatus::Approved).await
}

/// Reject a suggestion with an optional reason and record the decision in
/// `metrics`, as `terraphim-agent suggest reject` does.
///
/// # Errors
/// Store errors (for example an unknown ID) and metrics write failures.
pub async fn reject(
    store: &SharedLearningStore,
    metrics: &SuggestionMetrics,
    id: &str,
    reason: Option<&str>,
) -> anyhow::Result<SharedLearning> {
    store
        .reject(id, reason)
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    record_decision(store, metrics, id, SuggestionStatus::Rejected).await
}

async fn record_decision(
    store: &SharedLearningStore,
    metrics: &SuggestionMetrics,
    id: &str,
    status: SuggestionStatus,
) -> anyhow::Result<SharedLearning> {
    let entry = store.get(id).await.map_err(|e| anyhow::anyhow!("{}", e))?;
    metrics.append(SuggestionMetricsEntry {
        id: id.to_owned(),
        status,
        confidence: entry.bm25_confidence.unwrap_or(0.0),
        timestamp: Utc::now(),
        title: entry.title.clone(),
    })?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_entry(status: SuggestionStatus, title: &str) -> SuggestionMetricsEntry {
        SuggestionMetricsEntry {
            id: format!("id-{}", title),
            status,
            confidence: 0.5,
            timestamp: Utc::now(),
            title: title.to_string(),
        }
    }

    #[test]
    fn test_metrics_append_and_read() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("metrics.jsonl");
        let metrics = SuggestionMetrics::new(path.clone());

        metrics
            .append(make_entry(SuggestionStatus::Approved, "first"))
            .unwrap();
        metrics
            .append(make_entry(SuggestionStatus::Rejected, "second"))
            .unwrap();

        let entries = metrics.read_recent(10).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].status, SuggestionStatus::Approved);
        assert_eq!(entries[1].status, SuggestionStatus::Rejected);
    }

    #[test]
    fn test_metrics_summary() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("metrics.jsonl");
        let metrics = SuggestionMetrics::new(path);

        metrics
            .append(make_entry(SuggestionStatus::Approved, "a"))
            .unwrap();
        metrics
            .append(make_entry(SuggestionStatus::Approved, "b"))
            .unwrap();
        metrics
            .append(make_entry(SuggestionStatus::Rejected, "c"))
            .unwrap();
        metrics
            .append(make_entry(SuggestionStatus::Pending, "d"))
            .unwrap();

        let summary = metrics.summary().unwrap();
        assert_eq!(summary.total, 4);
        assert_eq!(summary.approved, 2);
        assert_eq!(summary.rejected, 1);
        assert_eq!(summary.pending, 1);
        assert!((summary.approval_rate - 0.6667).abs() < 0.01);
    }

    #[test]
    fn test_metrics_read_recent_limit() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("metrics.jsonl");
        let metrics = SuggestionMetrics::new(path);

        for i in 0..5 {
            metrics
                .append(make_entry(SuggestionStatus::Pending, &format!("e{}", i)))
                .unwrap();
        }

        let entries = metrics.read_recent(3).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].title, "e2");
    }

    #[test]
    fn test_metrics_empty_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("metrics.jsonl");
        let metrics = SuggestionMetrics::new(path);

        let entries = metrics.read_recent(10).unwrap();
        assert!(entries.is_empty());

        let summary = metrics.summary().unwrap();
        assert_eq!(summary.total, 0);
    }

    /// Approve and reject go through a real store on disk, persist the new
    /// status and trust, and append one metrics line each.
    #[tokio::test]
    async fn approve_and_reject_persist_and_record_metrics() {
        use crate::shared_learning::{
            MarkdownStoreConfig, SharedLearningSource, StoreConfig, TrustLevel,
        };

        let dir = tempfile::tempdir().unwrap();
        let config = StoreConfig::default().with_markdown_config(MarkdownStoreConfig {
            learnings_dir: dir.path().join("learnings"),
            shared_dir_name: "shared".to_string(),
        });
        let store = SharedLearningStore::open(config.clone()).await.unwrap();
        let metrics = SuggestionMetrics::new(dir.path().join("metrics.jsonl"));
        let keep = SharedLearning::new(
            "Use bun".to_string(),
            "bun install".to_string(),
            SharedLearningSource::BashHook,
            "agent-a".to_string(),
        );
        let drop_it = SharedLearning::new(
            "Use npm".to_string(),
            "npm install".to_string(),
            SharedLearningSource::BashHook,
            "agent-a".to_string(),
        );
        let (keep_id, drop_id) = (keep.id.clone(), drop_it.id.clone());
        store.insert(keep).await.unwrap();
        store.insert(drop_it).await.unwrap();

        let approved = approve(&store, &metrics, &keep_id).await.unwrap();
        let rejected = reject(&store, &metrics, &drop_id, Some("wrong tool"))
            .await
            .unwrap();

        assert_eq!(approved.suggestion_status, SuggestionStatus::Approved);
        assert_eq!(approved.trust_level, TrustLevel::L3);
        assert_eq!(rejected.suggestion_status, SuggestionStatus::Rejected);
        assert_eq!(rejected.rejection_reason.as_deref(), Some("wrong tool"));

        let reopened = SharedLearningStore::open(config).await.unwrap();
        assert_eq!(
            reopened.get(&keep_id).await.unwrap().suggestion_status,
            SuggestionStatus::Approved
        );
        let summary = metrics.summary().unwrap();
        assert_eq!((summary.approved, summary.rejected), (1, 1));
        assert!(approve(&store, &metrics, "no-such-id").await.is_err());
    }
}
