//! Learning capture: failed commands and corrections stored as Markdown.
//!
//! Moved out of `terraphim_agent::learnings` (terraphim-clients#571). The
//! on-disk format and location are unchanged, so the CLI and this crate read
//! and write the same files.
//!
//! ```text
//! Failed Command -> Secret Redaction -> Store as Markdown -> Query with KG Expansion
//! ```

pub mod api;
pub mod capture;
pub mod compile;
pub mod export_kg;
pub mod redaction;
#[cfg(feature = "shared-learning")]
pub mod suggest;

pub use api::{LEARNING_TRUST, LearningHit, Learnings};
pub use capture::{
    CapturedLearning, CorrectionEvent, CorrectionType, ImportanceScore, LearningContext,
    LearningEntry, LearningError, LearningSource, annotate_with_entities, annotate_with_thesaurus,
    build_kg_thesaurus_with_hash, capture_correction, capture_failed_command, correct_learning,
    find_kg_dir, list_all_entries, list_learnings, query_all_entries, query_all_entries_semantic,
};
pub use compile::{compile_corrections_to_thesaurus, merge_thesauruses, write_thesaurus_json};
pub use export_kg::{CorrectionTypeFilter, export_corrections_as_kg};
pub use redaction::redact_secrets;

use std::path::PathBuf;

/// Configuration for learning capture.
#[derive(Debug, Clone)]
pub struct LearningCaptureConfig {
    /// Project-specific learnings directory
    pub project_dir: PathBuf,
    /// Global fallback directory
    pub global_dir: PathBuf,
    /// Enable capture
    pub enabled: bool,
    /// Patterns to ignore (glob-style)
    pub ignore_patterns: Vec<String>,
}

impl Default for LearningCaptureConfig {
    fn default() -> Self {
        let project_dir = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".terraphim")
            .join("learnings");

        // Honour TERRAPHIM_DEFAULT_DATA_PATH so tests can steer the storage
        // location without depending on the platform-specific dirs::data_dir()
        // behaviour (which ignores XDG_DATA_HOME on macOS/Windows). This brings
        // the hook path into line with terraphim_settings::DeviceSettings, which
        // already reads the same env var. Refs #144.
        let global_dir = if let Ok(p) = std::env::var("TERRAPHIM_DEFAULT_DATA_PATH") {
            PathBuf::from(p).join("terraphim").join("learnings")
        } else {
            dirs::data_dir()
                .unwrap_or_else(|| PathBuf::from("~/.local/share"))
                .join("terraphim")
                .join("learnings")
        };

        Self {
            project_dir,
            global_dir,
            enabled: true,
            ignore_patterns: vec![
                "cargo test*".to_string(),
                "npm test*".to_string(),
                "pytest*".to_string(),
                "yarn test*".to_string(),
            ],
        }
    }
}

impl LearningCaptureConfig {
    /// Create config with custom directories
    pub fn new(project_dir: PathBuf, global_dir: PathBuf) -> Self {
        Self {
            project_dir,
            global_dir,
            ..Default::default()
        }
    }

    /// Determine storage location based on availability.
    ///
    /// When `TERRAPHIM_DEFAULT_DATA_PATH` is set (e.g. by hermetic tests via
    /// `support::cli_test_env::create_hermetic_root`), it always wins — the
    /// env var explicitly steers storage to a known location. Otherwise,
    /// project directory takes precedence over the global fallback so the
    /// in-repo `.terraphim/learnings/` is preferred. Refs #144.
    pub fn storage_location(&self) -> PathBuf {
        if std::env::var_os("TERRAPHIM_DEFAULT_DATA_PATH").is_some() {
            return self.global_dir.clone();
        }
        if self.project_dir.exists()
            || self
                .project_dir
                .parent()
                .map(|p| p.exists())
                .unwrap_or(false)
        {
            self.project_dir.clone()
        } else {
            self.global_dir.clone()
        }
    }

    /// Check if a command should be ignored based on patterns
    pub fn should_ignore(&self, command: &str) -> bool {
        for pattern in &self.ignore_patterns {
            if let Ok(glob) = glob::Pattern::new(pattern)
                && glob.matches(command)
            {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = LearningCaptureConfig::default();
        assert!(config.enabled);
        assert!(!config.ignore_patterns.is_empty());
    }

    #[test]
    fn test_should_ignore_test_commands() {
        let config = LearningCaptureConfig::default();
        assert!(config.should_ignore("cargo test"));
        assert!(config.should_ignore("cargo test --lib"));
        assert!(config.should_ignore("npm test"));
        assert!(config.should_ignore("pytest tests/"));
        assert!(!config.should_ignore("cargo build"));
        assert!(!config.should_ignore("git push"));
    }

    #[test]
    fn test_storage_location_prefers_project() {
        let config = LearningCaptureConfig::default();
        // If project dir's parent exists, prefer project
        let location = config.storage_location();
        assert!(location.ends_with("learnings"));
    }
}
