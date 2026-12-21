//! Typed learnings API over the directories `terraphim-agent learn` uses.
//!
//! [`Learnings`] resolves storage with the same [`LearningCaptureConfig`] the
//! CLI builds, then calls the same capture, query and correction functions,
//! so a learning written here is listed by `terraphim-agent learn query` and
//! the reverse. Nothing here runs the captured command.

use std::path::PathBuf;

use terraphim_types::shared_learning::TrustLevel;

use super::LearningCaptureConfig;
use super::capture::{
    LearningEntry, LearningError, LearningSource, capture_failed_command, correct_learning,
    query_all_entries,
};

/// Trust level of every local learning.
///
/// Local learnings are captured automatically and nothing records their
/// validation, so they are unverified (L1). Promotion to L2 or L3 happens in
/// the shared learning store.
pub const LEARNING_TRUST: TrustLevel = TrustLevel::L1;

/// One learning returned by [`Learnings::query`].
#[derive(Debug, Clone)]
pub struct LearningHit {
    /// The stored entry: a failed command, a correction or a procedure.
    pub entry: LearningEntry,
    /// Whether it was captured into the project or the global directory.
    pub source: LearningSource,
    /// Knowledge-graph concepts recorded for a failed command; empty for
    /// corrections and procedures, which record none.
    pub concepts: Vec<String>,
    /// Always [`LEARNING_TRUST`].
    pub trust: TrustLevel,
}

/// Learning capture, query and correction over one storage configuration.
#[derive(Debug, Clone)]
pub struct Learnings {
    config: LearningCaptureConfig,
}

impl Learnings {
    /// Use explicit project and global directories.
    pub fn new(config: LearningCaptureConfig) -> Self {
        Self { config }
    }

    /// Use the directories the CLI uses: `.terraphim/learnings` under the
    /// working directory when its parent exists, else the global data
    /// directory; `TERRAPHIM_DEFAULT_DATA_PATH` selects the global one.
    pub fn for_cli() -> Self {
        Self::new(LearningCaptureConfig::default())
    }

    /// Directory reads and writes go to.
    pub fn storage_dir(&self) -> PathBuf {
        self.config.storage_location()
    }

    /// Record a failed command. The command is stored, never executed.
    ///
    /// # Errors
    /// [`LearningError::Ignored`] for ignored commands, and storage errors.
    pub fn capture(
        &self,
        command: &str,
        error_output: &str,
        exit_code: i32,
    ) -> Result<PathBuf, LearningError> {
        capture_failed_command(command, error_output, exit_code, &self.config)
    }

    /// Learnings whose text contains `pattern` (or equals it when `exact`).
    ///
    /// # Errors
    /// Storage and parse errors.
    pub fn query(&self, pattern: &str, exact: bool) -> Result<Vec<LearningHit>, LearningError> {
        Ok(query_all_entries(&self.storage_dir(), pattern, exact)?
            .into_iter()
            .map(|entry| LearningHit {
                source: entry.source().clone(),
                concepts: entry.entities().to_vec(),
                entry,
                trust: LEARNING_TRUST,
            })
            .collect())
    }

    /// Attach a correction to the learning with this ID.
    ///
    /// # Errors
    /// [`LearningError::NotFound`] for an unknown ID, and storage errors.
    pub fn correct(&self, id: &str, correction: &str) -> Result<PathBuf, LearningError> {
        correct_learning(&self.storage_dir(), id, correction)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn learnings() -> (tempfile::TempDir, Learnings) {
        let root = tempfile::tempdir().unwrap();
        // The project parent does not exist, so the explicit global
        // directory is selected whether or not the environment override is
        // set.
        let config = LearningCaptureConfig::new(
            root.path().join("absent-project/learnings"),
            root.path().join("global"),
        );
        (root, Learnings::new(config))
    }

    #[test]
    fn capture_query_and_correct_round_trip() {
        let (root, learnings) = learnings();

        let path = learnings
            .capture("git push --force origin main", "remote: rejected", 1)
            .unwrap();
        assert!(path.starts_with(root.path().join("global")));

        let hits = learnings.query("git push", false).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, LearningSource::Global);
        assert_eq!(hits[0].trust, TrustLevel::L1);
        let id = hits[0].entry.id().to_owned();

        learnings
            .correct(&id, "git push --force-with-lease")
            .unwrap();
        let corrected = learnings.query("git push", false).unwrap();
        match &corrected[0].entry {
            LearningEntry::Learning(learning) => assert_eq!(
                learning.correction.as_deref(),
                Some("git push --force-with-lease")
            ),
            other => panic!("expected a learning, got {other:?}"),
        }
        assert!(learnings.correct("no-such-id", "x").is_err());
    }
}
