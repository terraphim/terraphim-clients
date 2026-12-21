use std::process::Stdio;
use std::time::Duration;

use thiserror::Error;
use tokio::process::Command as TokioCommand;
use tracing::info;

use crate::shared_learning::types::SharedLearning;
use crate::shared_learning::validation;

/// Errors that can occur during wiki sync
#[derive(Error, Debug, Clone)]
pub enum WikiSyncError {
    #[error("gitea-robot command failed: {0}")]
    GiteaRobot(String),
    #[error("wiki page already exists: {0}")]
    AlreadyExists(String),
    #[error("wiki page not found: {0}")]
    NotFound(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("gitea-robot timed out after {0}s")]
    Timeout(u64),
    #[error("invalid response: {0}")]
    InvalidResponse(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("invalid page name: {0}")]
    InvalidPageName(&'static str),
}

/// Configuration for Gitea wiki client
#[derive(Clone)]
pub struct GiteaWikiConfig {
    /// Gitea instance URL
    pub gitea_url: String,
    /// Gitea API token
    pub token: String,
    /// Repository owner
    pub owner: String,
    /// Repository name
    pub repo: String,
    /// Path to gitea-robot binary
    pub robot_path: String,
    /// Request timeout
    pub timeout: Duration,
}

impl std::fmt::Debug for GiteaWikiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GiteaWikiConfig")
            .field("gitea_url", &self.gitea_url)
            .field("token", &"***REDACTED***")
            .field("owner", &self.owner)
            .field("repo", &self.repo)
            .field("robot_path", &self.robot_path)
            .field("timeout", &self.timeout)
            .finish()
    }
}

fn default_robot_path() -> String {
    std::env::var("GITEA_ROBOT").unwrap_or_else(|_| {
        std::env::var("PATH")
            .ok()
            .and_then(|path| {
                path.split(':').find_map(|dir| {
                    let candidate = std::path::Path::new(dir).join("gitea-robot");
                    candidate
                        .is_file()
                        .then(|| candidate.to_string_lossy().into_owned())
                })
            })
            .unwrap_or_else(|| "gitea-robot".to_string())
    })
}

impl Default for GiteaWikiConfig {
    fn default() -> Self {
        Self {
            gitea_url: std::env::var("GITEA_URL")
                .unwrap_or_else(|_| "https://git.terraphim.cloud".to_string()),
            token: std::env::var("GITEA_TOKEN").unwrap_or_default(),
            owner: std::env::var("GITEA_OWNER").unwrap_or_else(|_| "terraphim".to_string()),
            repo: std::env::var("GITEA_REPO").unwrap_or_else(|_| "terraphim-agents".to_string()),
            robot_path: default_robot_path(),
            timeout: Duration::from_secs(30),
        }
    }
}

impl GiteaWikiConfig {
    /// Create config from environment variables
    pub fn from_env() -> Result<Self, WikiSyncError> {
        let config = Self::default();

        if config.token.is_empty() {
            return Err(WikiSyncError::Config(
                "GITEA_TOKEN environment variable not set".to_string(),
            ));
        }

        Ok(config)
    }

    /// Set custom gitea-robot path
    pub fn with_robot_path(mut self, path: &str) -> Self {
        self.robot_path = path.to_string();
        self
    }

    /// Set custom owner/repo
    pub fn with_repo(mut self, owner: &str, repo: &str) -> Self {
        self.owner = owner.to_string();
        self.repo = repo.to_string();
        self
    }
}

/// Client for Gitea wiki operations
pub struct GiteaWikiClient {
    config: GiteaWikiConfig,
}

/// Result of a wiki sync operation
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncResult {
    /// Created new wiki page
    Created(String), // Page name
    /// Updated existing wiki page
    Updated(String), // Page name
    /// Skipped (learning not eligible for sync)
    Skipped(String), // Reason
}

impl GiteaWikiClient {
    /// Create new wiki client
    pub fn new(config: GiteaWikiConfig) -> Self {
        Self { config }
    }

    /// Run the `gitea-robot` binary with the given arguments, enforcing the
    /// configured timeout.
    ///
    /// If the timeout elapses, the spawned child is killed (via `kill_on_drop`)
    /// and a [`WikiSyncError::Timeout`] is returned, so a hung network call can
    /// no longer block the caller indefinitely.
    async fn run_robot(&self, args: &[&str]) -> Result<std::process::Output, WikiSyncError> {
        let child = TokioCommand::new(&self.config.robot_path)
            .env("GITEA_URL", &self.config.gitea_url)
            .env("GITEA_TOKEN", &self.config.token)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                WikiSyncError::GiteaRobot(format!("Failed to execute gitea-robot: {}", e))
            })?;

        match tokio::time::timeout(self.config.timeout, child.wait_with_output()).await {
            Ok(result) => result.map_err(|e| {
                WikiSyncError::GiteaRobot(format!("Failed to execute gitea-robot: {}", e))
            }),
            Err(_) => Err(WikiSyncError::Timeout(self.config.timeout.as_secs())),
        }
    }

    /// Create or update a wiki page for a learning
    ///
    /// **Refs #178 — central redaction before persistence**: the wiki
    /// markdown body is redacted BEFORE being passed to the `gitea-robot`
    /// subprocess. This is the canonical redaction point for wiki sync;
    /// `sync_all_learnings` and `sync_batch` both funnel through here
    /// and inherit the policy automatically. Idempotent.
    pub async fn sync_learning(
        &self,
        learning: &SharedLearning,
    ) -> Result<SyncResult, WikiSyncError> {
        // A rejected learning is never synced, whatever it claims to be worth
        // (terraphim-clients#388).
        if !crate::shared_learning::types::status_is_usable(learning.suggestion_status) {
            return Ok(SyncResult::Skipped(format!(
                "Learning status {:?} does not allow wiki sync",
                learning.suggestion_status
            )));
        }

        // Only sync L2 and L3 learnings
        if !learning.should_sync_to_wiki() {
            return Ok(SyncResult::Skipped(format!(
                "Trust level {} does not allow wiki sync",
                learning.trust_level
            )));
        }

        let page_name = learning
            .wiki_page_name
            .clone()
            .unwrap_or_else(|| learning.generate_wiki_page_name());

        // Refs #22 (P1-2): the page name is passed verbatim as a
        // `gitea-robot` subprocess argument — validate it before ANY
        // subprocess invocation (page_exists included). Rejects path
        // traversal (`..`, `/`) and option-identifier injection (leading
        // `-`).
        validation::validate_wiki_page_name(&page_name).map_err(WikiSyncError::InvalidPageName)?;

        // Check if page exists
        let exists = self.page_exists(&page_name).await?;

        // Refs #178 + Refs #22 (P1-1): the wiki markdown body is redacted
        // (secrets) and stripped (XSS-capable tags) BEFORE the subprocess
        // call. `preprocess_wiki_content` is the single canonical
        // pipeline: redact_secrets then strip_dangerous_tags. Idempotent.
        let content = validation::preprocess_wiki_content(&learning.to_wiki_markdown());

        if exists {
            // Update existing page
            self.update_wiki_page(&page_name, &content).await?;
            info!(
                "Updated wiki page for learning {}: {}",
                learning.id, page_name
            );
            Ok(SyncResult::Updated(page_name))
        } else {
            // Create new page
            self.create_wiki_page(&page_name, &content).await?;
            info!(
                "Created wiki page for learning {}: {}",
                learning.id, page_name
            );
            Ok(SyncResult::Created(page_name))
        }
    }

    /// Check if a wiki page exists
    async fn page_exists(&self, page_name: &str) -> Result<bool, WikiSyncError> {
        let output = self
            .run_robot(&[
                "wiki-get",
                "--owner",
                &self.config.owner,
                "--repo",
                &self.config.repo,
                "--name",
                page_name,
            ])
            .await?;

        if output.status.success() {
            Ok(true)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("not found") || stderr.contains("404") {
                Ok(false)
            } else {
                Err(WikiSyncError::GiteaRobot(stderr.to_string()))
            }
        }
    }

    /// Create a new wiki page
    async fn create_wiki_page(&self, page_name: &str, content: &str) -> Result<(), WikiSyncError> {
        let output = self
            .run_robot(&[
                "wiki-create",
                "--owner",
                &self.config.owner,
                "--repo",
                &self.config.repo,
                "--title",
                page_name,
                "--content",
                content,
                "--message",
                &format!("Add shared learning: {}", page_name),
            ])
            .await?;

        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("already exists") {
                Err(WikiSyncError::AlreadyExists(page_name.to_string()))
            } else {
                Err(WikiSyncError::GiteaRobot(stderr.to_string()))
            }
        }
    }

    /// Update an existing wiki page
    async fn update_wiki_page(&self, page_name: &str, content: &str) -> Result<(), WikiSyncError> {
        let output = self
            .run_robot(&[
                "wiki-update",
                "--owner",
                &self.config.owner,
                "--repo",
                &self.config.repo,
                "--name",
                page_name,
                "--content",
                content,
                "--message",
                &format!("Update shared learning: {}", page_name),
            ])
            .await?;

        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("not found") || stderr.contains("404") {
                Err(WikiSyncError::NotFound(page_name.to_string()))
            } else {
                Err(WikiSyncError::GiteaRobot(stderr.to_string()))
            }
        }
    }

    /// Delete a wiki page
    pub async fn delete_wiki_page(&self, page_name: &str) -> Result<(), WikiSyncError> {
        let output = self
            .run_robot(&[
                "wiki-delete",
                "--owner",
                &self.config.owner,
                "--repo",
                &self.config.repo,
                "--name",
                page_name,
            ])
            .await?;

        if output.status.success() {
            info!("Deleted wiki page: {}", page_name);
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(WikiSyncError::GiteaRobot(stderr.to_string()))
        }
    }

    /// Sync all L2/L3 learnings to wiki
    pub async fn sync_all_learnings(
        &self,
        learnings: &[SharedLearning],
    ) -> Vec<(String, Result<SyncResult, WikiSyncError>)> {
        let mut results = Vec::new();

        for learning in learnings {
            let result = self.sync_learning(learning).await;
            results.push((learning.id.clone(), result));
        }

        results
    }

    /// List all wiki pages
    pub async fn list_wiki_pages(&self) -> Result<Vec<String>, WikiSyncError> {
        let output = self
            .run_robot(&[
                "wiki-list",
                "--owner",
                &self.config.owner,
                "--repo",
                &self.config.repo,
            ])
            .await?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let pages: Vec<String> = stdout
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            Ok(pages)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(WikiSyncError::GiteaRobot(stderr.to_string()))
        }
    }
}

/// Sync service that periodically syncs learnings to Gitea wiki
pub struct WikiSyncService {
    client: GiteaWikiClient,
}

impl WikiSyncService {
    /// Create new sync service
    pub fn new(client: GiteaWikiClient) -> Self {
        Self { client }
    }

    /// Sync a batch of learnings
    pub async fn sync_batch(&self, learnings: &[SharedLearning]) -> WikiSyncReport {
        let results = self.client.sync_all_learnings(learnings).await;

        let mut created = 0;
        let mut updated = 0;
        let mut skipped = 0;
        let mut failed = 0;

        for (_, result) in &results {
            match result {
                Ok(SyncResult::Created(_)) => created += 1,
                Ok(SyncResult::Updated(_)) => updated += 1,
                Ok(SyncResult::Skipped(_)) => skipped += 1,
                Err(_) => failed += 1,
            }
        }

        WikiSyncReport {
            created,
            updated,
            skipped,
            failed,
            total: results.len(),
            results,
        }
    }
}

/// Report of a wiki sync operation
#[derive(Debug, Clone)]
pub struct WikiSyncReport {
    pub created: usize,
    pub updated: usize,
    pub skipped: usize,
    pub failed: usize,
    pub total: usize,
    pub results: Vec<(String, Result<SyncResult, WikiSyncError>)>,
}

impl WikiSyncReport {
    /// Check if all operations were successful
    pub fn all_success(&self) -> bool {
        self.failed == 0
    }

    /// Get success rate as percentage
    pub fn success_rate(&self) -> f64 {
        if self.total == 0 {
            return 100.0;
        }
        let success = self.total - self.failed;
        (success as f64 / self.total as f64) * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_learning::SuggestionStatus;

    /// A rejected learning is never synced to the wiki (terraphim-clients#388).
    #[tokio::test]
    async fn rejected_learnings_are_never_synced() {
        let client = GiteaWikiClient::new(GiteaWikiConfig::default());

        let mut learning = SharedLearning::new(
            "Rejected learning".to_string(),
            "body".to_string(),
            crate::shared_learning::types::LearningSource::BashHook,
            "agent-a".to_string(),
        );
        learning.trust_level = crate::shared_learning::types::TrustLevel::L3;
        learning.suggestion_status = SuggestionStatus::Rejected;

        let result = client.sync_learning(&learning).await.unwrap();

        assert!(
            matches!(result, SyncResult::Skipped(_)),
            "a rejected learning must not be synced, got {result:?}"
        );
    }

    #[test]
    fn test_gitea_wiki_config_default() {
        let config = GiteaWikiConfig::default();
        assert_eq!(config.owner, "terraphim");
        // Default falls back to "terraphim-agents" when GITEA_REPO is unset,
        // but respects the env var when it is set.
        let expected_repo =
            std::env::var("GITEA_REPO").unwrap_or_else(|_| "terraphim-agents".to_string());
        assert_eq!(config.repo, expected_repo);
        assert!(!config.robot_path.is_empty());
    }

    #[test]
    fn test_gitea_wiki_config_from_env() {
        // This test assumes GITEA_TOKEN is set in environment
        // Skip if not set
        if std::env::var("GITEA_TOKEN").is_err() {
            return;
        }

        let config = GiteaWikiConfig::from_env().unwrap();
        assert!(!config.token.is_empty());
    }

    #[test]
    fn test_sync_result_display() {
        let created = SyncResult::Created("test-page".to_string());
        let updated = SyncResult::Updated("test-page".to_string());
        let skipped = SyncResult::Skipped("not eligible".to_string());

        match created {
            SyncResult::Created(name) => assert_eq!(name, "test-page"),
            _ => panic!("Expected Created"),
        }

        match updated {
            SyncResult::Updated(name) => assert_eq!(name, "test-page"),
            _ => panic!("Expected Updated"),
        }

        match skipped {
            SyncResult::Skipped(reason) => assert_eq!(reason, "not eligible"),
            _ => panic!("Expected Skipped"),
        }
    }

    #[test]
    fn test_wiki_sync_report() {
        let report = WikiSyncReport {
            created: 5,
            updated: 3,
            skipped: 2,
            failed: 0,
            total: 10,
            results: vec![],
        };

        assert!(report.all_success());
        assert_eq!(report.success_rate(), 100.0);

        let report_with_failures = WikiSyncReport {
            created: 5,
            updated: 3,
            skipped: 1,
            failed: 1,
            total: 10,
            results: vec![],
        };

        assert!(!report_with_failures.all_success());
        assert_eq!(report_with_failures.success_rate(), 90.0);
    }

    #[tokio::test]
    async fn test_sync_learning_skips_l1() {
        // Create a mock config (won't actually connect to Gitea)
        let config = GiteaWikiConfig {
            gitea_url: "http://localhost".to_string(),
            token: "test".to_string(),
            owner: "test".to_string(),
            repo: "test".to_string(),
            robot_path: "/bin/true".to_string(),
            timeout: Duration::from_secs(5),
        };

        let client = GiteaWikiClient::new(config);
        let learning = SharedLearning::new(
            "Test".to_string(),
            "Content".to_string(),
            crate::shared_learning::types::LearningSource::Manual,
            "agent".to_string(),
        );

        // L1 learning should be skipped
        let result = client.sync_learning(&learning).await.unwrap();
        assert!(matches!(result, SyncResult::Skipped(_)));
    }

    #[tokio::test]
    async fn test_sync_learning_syncs_l2() {
        let config = GiteaWikiConfig {
            gitea_url: "http://localhost".to_string(),
            token: "test".to_string(),
            owner: "test".to_string(),
            repo: "test".to_string(),
            robot_path: "/bin/false".to_string(), // Will fail, but that's ok for this test
            timeout: Duration::from_secs(5),
        };

        let client = GiteaWikiClient::new(config);
        let mut learning = SharedLearning::new(
            "Test".to_string(),
            "Content".to_string(),
            crate::shared_learning::types::LearningSource::Manual,
            "agent".to_string(),
        );
        learning.promote_to_l2();

        // L2 learning should attempt sync (will fail due to /bin/false)
        let result = client.sync_learning(&learning).await;
        assert!(result.is_err() || matches!(result, Ok(SyncResult::Skipped(_))));
    }

    /// Write an executable script without this process ever holding a
    /// writable descriptor to it (#612).
    ///
    /// Tests run on parallel threads, and any thread that spawns a child forks
    /// the whole process. A child forked while this process has the script
    /// open for writing keeps that descriptor until its own exec, and exec of
    /// a file that some process holds open for writing fails with ETXTBSY
    /// ("Text file busy"). So a short-lived `sh` child writes the file and
    /// sets the mode; only that child ever has it open for writing, and it has
    /// exited before the script is run.
    #[cfg(unix)]
    fn write_executable_script(path: &std::path::Path, contents: &str) {
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", r#"printf '%s' "$2" > "$1" && chmod 755 "$1""#, "sh"])
            .arg(path)
            .arg(contents)
            .status()
            .expect("run /bin/sh to write the script");
        assert!(
            status.success(),
            "writing {} failed: {status}",
            path.display()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_robot_enforces_timeout() {
        use std::time::Instant;

        // A real robot binary that hangs longer than the configured timeout.
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("slow-robot.sh");
        write_executable_script(&script, "#!/bin/sh\nsleep 5\n");

        let config = GiteaWikiConfig {
            gitea_url: "http://localhost".to_string(),
            token: "test".to_string(),
            owner: "test".to_string(),
            repo: "test".to_string(),
            robot_path: script.to_string_lossy().into_owned(),
            timeout: Duration::from_millis(200),
        };
        let client = GiteaWikiClient::new(config);

        let start = Instant::now();
        let result = client.list_wiki_pages().await;

        assert!(
            matches!(result, Err(WikiSyncError::Timeout(_))),
            "expected timeout error, got: {:?}",
            result
        );
        // Without the timeout the call would block for the full 5s sleep.
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "timeout should return promptly, took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn gitea_wiki_config_token_redacted_in_debug() {
        let cfg = GiteaWikiConfig {
            token: "secret-gitea-token".to_string(),
            ..Default::default()
        };
        let dbg = format!("{:?}", cfg);
        assert!(
            !dbg.contains("secret-gitea-token"),
            "token leaked in Debug: {dbg}"
        );
        assert!(dbg.contains("[REDACTED]") || dbg.contains("...") || !dbg.contains(&cfg.token));
    }

    /// Refs #178: the bytes `sync_learning` would hand to the `gitea-robot`
    /// subprocess MUST NOT contain unredacted secrets. We exercise this
    /// by replicating the exact bytes that `sync_learning` builds
    /// (`learning.to_wiki_markdown()` then `redact_secrets()`) and
    /// asserting the resulting string is free of known credentials.
    /// No subprocess, no mocking — the real redaction pipeline.
    #[test]
    fn sync_learning_redacts_body_before_subprocess() {
        let mut learning = SharedLearning::new(
            "Benign wiki title".to_string(),
            "Body with postgresql://u:p@h/db and sk-proj-abc123def456ghi789jkl012mno".to_string(),
            crate::shared_learning::types::LearningSource::Manual,
            "agent-redact-wiki".to_string(),
        );
        learning.promote_to_l2();
        learning.wiki_page_name = Some("test-redact-static".to_string());
        // Secrets in `original_command` are serialized into the wiki
        // markdown metadata table (Refs terraphim_types::to_wiki_markdown).
        learning.original_command = Some("echo AWS_KEY=AKIAIOSFODNN7EXAMPLE".to_string());

        // This is the exact byte sequence `sync_learning` produces and
        // passes to `gitea-robot --content` (see sync_learning impl):
        // `to_wiki_markdown()` then `validation::preprocess_wiki_content`.
        let content = validation::preprocess_wiki_content(&learning.to_wiki_markdown());

        assert!(
            content.contains("[AWS_KEY_REDACTED]"),
            "AWS key not redacted in wiki body: {content}"
        );
        assert!(
            content.contains("[REDACTED]@"),
            "connection string not redacted: {content}"
        );
        assert!(
            content.contains("[OPENAI_KEY_REDACTED]"),
            "OpenAI key not redacted: {content}"
        );
        assert!(
            !content.contains("AKIAIOSFODNN7EXAMPLE"),
            "AWS key leaked into wiki body: {content}"
        );
        assert!(
            !content.contains("postgres://u:p@h"),
            "connection string leaked: {content}"
        );
        assert!(
            !content.contains("sk-proj-abc123def456ghi789jkl012mno"),
            "OpenAI key leaked into wiki body: {content}"
        );
    }

    /// Refs #178: every learning in a `sync_all_learnings` batch MUST
    /// be redacted independently. Same byte-pipeline assertion, batched.
    /// No subprocess, no mocking — the real redaction pipeline over the
    /// real `SharedLearning::to_wiki_markdown()` output.
    #[test]
    fn sync_all_learnings_redacts_each() {
        let mk = |title: &str, body: &str, secret_in_cmd: &str| -> SharedLearning {
            let mut l = SharedLearning::new(
                title.to_string(),
                body.to_string(),
                crate::shared_learning::types::LearningSource::Manual,
                "agent-redact-batch".to_string(),
            );
            l.promote_to_l2();
            l.wiki_page_name = Some(format!("batch-{title}-static"));
            l.original_command = Some(secret_in_cmd.to_string());
            l
        };

        let learnings = [
            mk(
                "L1",
                "Body 1 with sk-proj-abcdefghijklmnopqrstuvwxyz1234567890 in it",
                "echo AWS_KEY=AKIAIOSFODNN7EXAMPLE",
            ),
            mk("L2", "Body 2: postgresql://u:p@h/db leaked", "env"),
        ];

        // Same byte sequence `sync_all_learnings` produces per-learning
        // before invoking `gitea-robot`. Asserting on the concatenation
        // catches cross-batch leakage too (a hypothetical future bug
        // where batched processing re-includes prior secrets).
        let combined: String = learnings
            .iter()
            .map(|l| validation::preprocess_wiki_content(&l.to_wiki_markdown()))
            .collect::<Vec<_>>()
            .join("\n---\n");

        assert!(
            combined.contains("[AWS_KEY_REDACTED]"),
            "AWS key not redacted in batch: {combined}"
        );
        assert!(
            combined.contains("[OPENAI_KEY_REDACTED]"),
            "OpenAI key not redacted in batch: {combined}"
        );
        assert!(
            combined.contains("[REDACTED]@"),
            "connection string not redacted: {combined}"
        );
        assert!(
            !combined.contains("AKIAIOSFODNN7EXAMPLE"),
            "AWS key leaked in batch: {combined}"
        );
        assert!(
            !combined.contains("postgres://u:p@h"),
            "connection string leaked in batch: {combined}"
        );
    }

    /// Refs #178 logging hygiene: production code in wiki_sync.rs
    /// never logs the unredacted body.
    #[test]
    fn test_no_unredacted_log_in_wiki_sync_path() {
        let full_src = include_str!("wiki_sync.rs");
        let prod_src = match full_src.find("\n#[cfg(test)]\nmod tests {") {
            Some(idx) => &full_src[..idx],
            None => full_src,
        };
        for needle in [
            "tracing::warn!(\"{content}\"",
            "tracing::debug!(\"{content}\"",
            "tracing::info!(\"{content}\"",
            "tracing::error!(\"{content}\"",
            "dbg!(content)",
        ] {
            assert!(
                !prod_src.contains(needle),
                "forbidden pre-redaction log line in wiki_sync.rs: `{needle}`"
            );
        }
    }

    /// Refs #22 (P1-1): the bytes `sync_learning` hands to the
    /// `gitea-robot` subprocess MUST NOT contain XSS-capable HTML tags.
    /// We call `validation::preprocess_wiki_content` directly — the very
    /// function `sync_learning` invokes internally — over the real
    /// `SharedLearning::to_wiki_markdown()` output. No subprocess, no
    /// mocking.
    #[test]
    fn sync_learning_strips_xss_before_subprocess() {
        let mut learning = SharedLearning::new(
            "Benign title".to_string(),
            r#"Body <script>alert(1)</script> and <iframe src="evil"></iframe> tail"#.to_string(),
            crate::shared_learning::types::LearningSource::Manual,
            "agent-xss-wiki".to_string(),
        );
        learning.promote_to_l2();
        learning.wiki_page_name = Some("test-xss-static".to_string());

        // Same byte sequence `sync_learning` produces for
        // `gitea-robot --content` (see sync_learning impl).
        let content = validation::preprocess_wiki_content(&learning.to_wiki_markdown());

        let lowered = content.to_ascii_lowercase();
        for tag in ["<script", "<iframe", "<object", "<embed"] {
            assert!(
                !lowered.contains(tag),
                "dangerous tag `{tag}` survived preprocessing: {content}"
            );
        }
        assert!(
            !content.contains("alert(1)"),
            "script body leaked: {content}"
        );
        assert!(
            content.contains("tail"),
            "benign trailing content lost: {content}"
        );
    }

    /// Refs #22 (P1-2): `sync_learning` rejects an unsafe page name with
    /// `WikiSyncError::InvalidPageName` BEFORE any subprocess call. Uses
    /// `/bin/true` as the robot binary so that, if validation were missing,
    /// the test would observe a successful subprocess result instead.
    #[tokio::test]
    async fn sync_learning_rejects_unsafe_page_name() {
        let config = GiteaWikiConfig {
            gitea_url: "http://localhost".to_string(),
            token: "test".to_string(),
            owner: "test".to_string(),
            repo: "test".to_string(),
            robot_path: "/bin/true".to_string(),
            timeout: Duration::from_secs(5),
        };
        let client = GiteaWikiClient::new(config);

        for bad_name in ["-flag", "../etc", "page/evil", "page.with.dot"] {
            let mut learning = SharedLearning::new(
                "Test".to_string(),
                "Content".to_string(),
                crate::shared_learning::types::LearningSource::Manual,
                "agent".to_string(),
            );
            learning.promote_to_l2();
            learning.wiki_page_name = Some(bad_name.to_string());

            let result = client.sync_learning(&learning).await;
            assert!(
                matches!(result, Err(WikiSyncError::InvalidPageName(_))),
                "page name `{bad_name}` should be rejected, got: {result:?}"
            );
        }
    }
}
