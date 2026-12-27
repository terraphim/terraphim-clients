//! Aider session connector
//!
//! Parses Aider's `.aider.chat.history.md` files into Terraphim Session objects.
//! Leverages `terraphim-markdown-parser` for heading extraction and AST parsing.

use std::path::{Path, PathBuf};

use crate::connector::{ConnectorStatus, ImportOptions, ImportRecord, SessionConnector};
use crate::model::{Message, MessageRole, Session, SessionMetadata};
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use regex::Regex;
use terraphim_markdown_parser::{extract_first_heading, normalize_markdown};
use tracing::{debug, info, warn};

/// Aider session connector
#[derive(Debug, Default)]
pub struct AiderConnector;

/// Parsed state for the Aider chat history parser
#[derive(Debug, Clone, PartialEq)]
enum ParseState {
    /// Looking for session start or user message
    Idle,
    /// Reading a user message (lines after `#### `)
    UserMessage,
    /// Reading assistant/tool output (lines after `> `)
    AssistantOutput,
}

/// A parsed message from Aider chat history
#[derive(Debug, Clone)]
struct AiderMessage {
    role: MessageRole,
    content: String,
    timestamp: Option<DateTime<Utc>>,
}

#[async_trait]
impl SessionConnector for AiderConnector {
    fn source_id(&self) -> &str {
        "aider"
    }

    fn display_name(&self) -> &str {
        "Aider"
    }

    fn detect(&self) -> ConnectorStatus {
        // Aider stores history in project directories, not a global location
        // We check for .aider.chat.history.md in common project locations
        if let Some(path) = self.default_path() {
            if path.exists() {
                let count = count_aider_history_files(&path);
                ConnectorStatus::Available {
                    path,
                    sessions_estimate: Some(count),
                }
            } else {
                ConnectorStatus::NotFound
            }
        } else {
            ConnectorStatus::NotFound
        }
    }

    fn default_path(&self) -> Option<PathBuf> {
        // Aider stores its history in the project directory, so there is no
        // global location to read: the current directory is the only candidate.
        //
        // It is only a candidate when it is inside the user's HOME. The other
        // connectors read a HOME-derived location (`~/.claude/projects`,
        // `~/.codex/sessions`, ...), and an isolated run - HOME pointed at a
        // temporary directory - must not import sessions from wherever it was
        // launched (terraphim-clients#397). A caller that knows better passes
        // the directory explicitly through `ImportOptions::path`.
        let cwd = std::env::current_dir().ok()?;
        let home = dirs::home_dir()?;
        if !is_inside_home(&cwd, &home) {
            return None;
        }
        Some(cwd)
    }

    async fn import(&self, options: &ImportOptions) -> Result<Vec<Session>> {
        self.import_recording(options, &mut ImportRecord::default())
            .await
    }

    async fn import_recording(
        &self,
        options: &ImportOptions,
        record: &mut ImportRecord,
    ) -> Result<Vec<Session>> {
        let base_path = options
            .path
            .clone()
            .or_else(|| self.default_path())
            .ok_or_else(|| anyhow::anyhow!("No path specified and default not found"))?;

        info!("Scanning for Aider sessions in: {}", base_path.display());

        let mut sessions = Vec::new();
        let (history_files, walk_errors) =
            find_aider_history_files(&base_path, options.limit).await?;
        for path in &walk_errors {
            record.report_skipped_source(path.clone());
        }

        info!("Found {} Aider history files", history_files.len());

        let mut parse_failures = 0_usize;
        for (idx, file_path) in history_files.iter().enumerate() {
            if idx > 0 && idx % 10 == 0 {
                info!("Parsed {}/{} Aider sessions...", idx, history_files.len());
            }

            match self.parse_history_file(file_path).await {
                Ok(session) => sessions.push(session),
                Err(e) => {
                    parse_failures += 1;
                    record.report_skipped_source(file_path.clone());
                    debug!("Failed to parse {}: {}", file_path.display(), e);
                }
            }
        }

        if parse_failures > 0 {
            warn!("Skipped {parse_failures} unreadable Aider session file(s)");
        }
        if !walk_errors.is_empty() {
            warn!(
                "Skipped {} unreadable Aider session path(s)",
                walk_errors.len()
            );
        }

        info!("Successfully imported {} Aider sessions", sessions.len());
        crate::redaction::redact_sessions(&mut sessions);
        Ok(sessions)
    }
}

/// Whether a directory is inside the user's home directory.
///
/// The Aider connector's only candidate location is the current directory
/// (Aider writes its history into the project), so the scan is allowed only
/// when that directory is inside HOME: an isolated run - HOME pointed at a
/// temporary directory - must not import sessions from wherever it was launched
/// (terraphim-clients#397).
fn is_inside_home(cwd: &Path, home: &Path) -> bool {
    // The comparison is canonical: the current directory is already canonical,
    // but HOME can be a symlink, and a lexical comparison would treat
    // "/home/user/../elsewhere" as inside HOME.
    let canonical_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let canonical_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    canonical_cwd.starts_with(&canonical_home)
}

impl AiderConnector {
    /// Parse a single `.aider.chat.history.md` file into a Session
    async fn parse_history_file(&self, file_path: &std::path::Path) -> Result<Session> {
        let content = tokio::fs::read_to_string(file_path).await?;
        let messages = parse_chat_history(&content)?;

        // Extract metadata from the file path and content
        let project_name = file_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        let session_id = format!(
            "aider-{}-{}",
            project_name,
            file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
        );

        // Extract session start time from first message or use file metadata
        let created_at = messages
            .first()
            .and_then(|m| m.timestamp)
            .unwrap_or_else(|| {
                std::fs::metadata(file_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|d| DateTime::from_timestamp(d.as_secs() as i64, 0))
                    .unwrap_or_else(Utc::now)
            });

        let terraphim_messages: Vec<Message> = messages
            .into_iter()
            .enumerate()
            .map(|(idx, m)| Message::text(idx, m.role, m.content))
            .collect();

        let metadata = SessionMetadata::new(
            file_path
                .parent()
                .and_then(|p| p.to_str())
                .map(|s| s.to_string()),
            None,
            vec!["aider".to_string(), "chat".to_string()],
            serde_json::json!({
                "title": format!("Aider session: {}", project_name),
                "description": format!("Aider chat session from {}", file_path.display()),
            }),
        );

        let started_at = jiff::Timestamp::from_second(created_at.timestamp()).ok();

        Ok(Session {
            id: session_id.clone(),
            source: "aider".to_string(),
            external_id: session_id,
            title: Some(format!("Aider session: {}", project_name)),
            source_path: file_path.to_path_buf(),
            started_at,
            ended_at: None,
            messages: terraphim_messages,
            metadata,
        })
    }
}

/// Parse Aider chat history markdown content into messages
///
/// Uses `terraphim-markdown-parser` for initial AST parsing to extract headings
/// and structured blocks, then applies a state machine to disambiguate between
/// user messages and assistant/tool output (both use `> ` prefix in Aider).
fn parse_chat_history(content: &str) -> Result<Vec<AiderMessage>> {
    let mut messages = Vec::new();
    let mut state = ParseState::Idle;
    let mut current_content = String::new();
    let mut current_role = MessageRole::User;
    let mut session_start: Option<DateTime<Utc>> = None;

    // Extract session start time from h1 heading using terraphim-markdown-parser
    if let Some(heading) = extract_first_heading(content) {
        // Parse: "aider chat started at YYYY-MM-DD HH:MM:SS"
        if let Some(dt_str) = heading.strip_prefix("aider chat started at ") {
            session_start = DateTime::parse_from_str(dt_str, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|dt| dt.with_timezone(&Utc));
        }
    }

    // Parse markdown for structured content extraction (used for headings)
    let _normalized = normalize_markdown(content)?;

    // Regex for session start line (fallback if heading parser misses it)
    let session_start_re =
        Regex::new(r"# aider chat started at (\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})").unwrap();

    for line in content.lines() {
        let trimmed = line.trim();

        // Check for session start (fallback)
        if let Some(caps) = session_start_re.captures(trimmed) {
            if let Some(dt_str) = caps.get(1) {
                session_start = DateTime::parse_from_str(dt_str.as_str(), "%Y-%m-%d %H:%M:%S")
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc));
            }

            // Save previous message if any
            if !current_content.is_empty() {
                messages.push(AiderMessage {
                    role: current_role.clone(),
                    content: current_content.trim().to_string(),
                    timestamp: session_start,
                });
            }

            state = ParseState::Idle;
            current_content.clear();
            continue;
        }

        // Check for user message start (h4 heading)
        if trimmed.starts_with("#### ") {
            // Save previous message if any
            if !current_content.is_empty() {
                messages.push(AiderMessage {
                    role: current_role.clone(),
                    content: current_content.trim().to_string(),
                    timestamp: session_start,
                });
            }

            current_role = MessageRole::User;
            current_content = trimmed.strip_prefix("#### ").unwrap_or("").to_string();
            state = ParseState::UserMessage;
            continue;
        }

        // Check for assistant/tool output start (blockquote)
        if trimmed.starts_with("> ") {
            // In Aider's format, `> ` can be either:
            // 1. Assistant output (actual response)
            // 2. Tool output (file edits, git commands, etc.)
            //
            // Heuristic: If we're in Idle state and see `> `, it's likely assistant output.
            // If we're already in AssistantOutput state, continue accumulating.
            // If we're in UserMessage state, this is a new assistant message.
            match state {
                ParseState::UserMessage => {
                    // Save user message
                    if !current_content.is_empty() {
                        messages.push(AiderMessage {
                            role: current_role.clone(),
                            content: current_content.trim().to_string(),
                            timestamp: session_start,
                        });
                    }

                    current_role = MessageRole::Assistant;
                    current_content = trimmed.strip_prefix("> ").unwrap_or("").to_string();
                    state = ParseState::AssistantOutput;
                }
                ParseState::Idle | ParseState::AssistantOutput => {
                    // Continue or start assistant output
                    if state == ParseState::Idle {
                        current_role = MessageRole::Assistant;
                        current_content.clear();
                    }
                    if !current_content.is_empty() {
                        current_content.push('\n');
                    }
                    current_content.push_str(trimmed.strip_prefix("> ").unwrap_or(""));
                    state = ParseState::AssistantOutput;
                }
            }
            continue;
        }

        // Continue current message (blank lines or continuation)
        match state {
            ParseState::UserMessage | ParseState::AssistantOutput => {
                if !current_content.is_empty() {
                    current_content.push('\n');
                }
                current_content.push_str(trimmed);
            }
            ParseState::Idle => {
                // Skip empty lines in idle state
                if !trimmed.is_empty() {
                    debug!("Unexpected content in idle state: {}", trimmed);
                }
            }
        }
    }

    // Don't forget the last message
    if !current_content.is_empty() {
        messages.push(AiderMessage {
            role: current_role,
            content: current_content.trim().to_string(),
            timestamp: session_start,
        });
    }

    Ok(messages)
}

/// Find all `.aider.chat.history.md` files in a directory tree.
///
/// Returns `(history files, walk error paths)`: a directory the walk cannot
/// descend into is reported alongside the files so the caller can surface it
/// as a skipped source rather than silently dropping it.
async fn find_aider_history_files(
    base_path: &std::path::Path,
    limit: Option<usize>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let base_path = base_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        let mut walk_errors = Vec::new();
        for entry in walkdir::WalkDir::new(base_path)
            .max_depth(MAX_IMPORT_DEPTH)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| !is_ignored_import_directory(entry))
        {
            match entry {
                Ok(entry) => {
                    if entry.file_type().is_file() && entry.file_name() == ".aider.chat.history.md"
                    {
                        files.push(entry.into_path());
                        if files.len() >= MAX_IMPORT_HITS {
                            break;
                        }
                    }
                }
                Err(error) => {
                    if let Some(path) = error.path() {
                        walk_errors.push(path.to_path_buf());
                    }
                }
            }
        }
        files.sort();
        if let Some(limit) = limit {
            files.truncate(limit);
        }
        (files, walk_errors)
    })
    .await
    .map_err(Into::into)
}

/// How deep to descend when importing from a project tree.
const MAX_IMPORT_DEPTH: usize = 8;

/// A safety cap for an unbounded import request.
const MAX_IMPORT_HITS: usize = 1_024;

fn is_ignored_import_directory(entry: &walkdir::DirEntry) -> bool {
    entry.depth() > 0
        && entry.file_type().is_dir()
        && matches!(
            entry.file_name().to_str(),
            Some(".git" | ".hg" | ".svn" | "node_modules" | "target" | ".venv" | "venv")
        )
}

/// How deep to descend when estimating. Aider history lives in project roots,
/// so anything deeper is almost certainly not worth the syscalls.
const MAX_DETECT_DEPTH: usize = 6;

/// Stop once we have this many hits. `detect` reports an estimate, so an exact
/// count over a large tree is not worth the walk.
const MAX_DETECT_HITS: usize = 64;

/// Count Aider history files, for a detection estimate.
///
/// Bounded deliberately. The previous implementation recursed with no depth cap
/// and used `Path::is_dir()`, which follows symlinks, so a link pointing at an
/// ancestor recursed forever -- one agent process was found spinning at 96% CPU
/// for nine days inside this function. The walk root is the current working
/// directory, so the tree shape is entirely outside our control. Refs #123.
///
/// `follow_links(false)` stops symlink cycles, `max_depth` bounds an
/// unexpectedly deep tree, and the hit cap bounds an unexpectedly wide one.
fn count_aider_history_files(base_path: &std::path::Path) -> usize {
    walkdir::WalkDir::new(base_path)
        .max_depth(MAX_DETECT_DEPTH)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_file() && entry.file_name() == ".aider.chat.history.md"
        })
        .take(MAX_DETECT_HITS)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_chat() {
        let content = r#"# aider chat started at 2025-06-19 14:32:16

#### Add a function to calculate fibonacci

> I'll add a fibonacci function to the math module.
>
> ```rust
> pub fn fibonacci(n: u32) -> u32 {
>     match n {
>         0 => 0,
>         1 => 1,
>         _ => fibonacci(n - 1) + fibonacci(n - 2),
>     }
> }
> ```
>
> Applied edit to src/math.rs

#### Now add tests for it

> I'll add tests for the fibonacci function.
>
> ```rust
> #[test]
> fn test_fibonacci() {
>     assert_eq!(fibonacci(0), 0);
>     assert_eq!(fibonacci(1), 1);
>     assert_eq!(fibonacci(10), 55);
> }
> ```
"#;

        let messages = parse_chat_history(content).unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].role, MessageRole::User);
        assert_eq!(messages[0].content, "Add a function to calculate fibonacci");
        assert_eq!(messages[1].role, MessageRole::Assistant);
        assert!(messages[1].content.contains("fibonacci function"));
        assert_eq!(messages[2].role, MessageRole::User);
        assert_eq!(messages[2].content, "Now add tests for it");
        assert_eq!(messages[3].role, MessageRole::Assistant);
    }

    #[test]
    fn test_parse_with_metadata() {
        let content = r#"# aider chat started at 2025-06-19 14:32:16

> Model: ollama_chat/qwen3:8b with whole edit format
> Git repo: /home/user/project
> Repo-map: using 1024 tokens

#### What files are in this project?

> Let me check what files are in the project.
>
> The project contains:
> - src/main.rs
> - Cargo.toml
"#;

        let messages = parse_chat_history(content).unwrap();
        // The metadata lines at the start should be treated as assistant output
        assert!(messages.len() >= 2);
        assert_eq!(messages.last().unwrap().role, MessageRole::Assistant);
    }

    /// A symlink pointing at an ancestor used to make `count_aider_history_files`
    /// recurse forever -- an agent process was found spinning at 96% CPU for nine
    /// days inside it. The walk root is the current working directory, so the tree
    /// shape is not ours to control. Refs #123.
    #[test]
    #[cfg(unix)]
    fn count_aider_history_files_terminates_on_symlink_cycle() {
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        std::fs::create_dir_all(root.join("project/nested")).expect("create dirs");
        std::fs::write(root.join("project/.aider.chat.history.md"), "# aider chat")
            .expect("write history");

        // project/nested/loop -> project, i.e. a cycle back to an ancestor.
        std::os::unix::fs::symlink(root.join("project"), root.join("project/nested/loop"))
            .expect("symlink");

        let started = Instant::now();
        let count = count_aider_history_files(root);
        let elapsed = started.elapsed();

        assert_eq!(count, 1, "should find the one real history file");
        assert!(
            elapsed < Duration::from_secs(5),
            "walk must terminate promptly, took {elapsed:?}"
        );
    }

    /// The depth cap must hold even without a cycle.
    #[test]
    fn count_aider_history_files_respects_depth_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut deep = dir.path().to_path_buf();
        for i in 0..(MAX_DETECT_DEPTH + 4) {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).expect("create deep tree");
        std::fs::write(deep.join(".aider.chat.history.md"), "# aider chat").expect("write");

        assert_eq!(
            count_aider_history_files(dir.path()),
            0,
            "a file below the depth cap must not be counted"
        );
    }

    #[tokio::test]
    async fn import_walk_is_bounded_and_skips_build_trees() {
        let dir = tempfile::tempdir().expect("tempdir");
        let visible = dir.path().join("project/.aider.chat.history.md");
        let ignored = dir
            .path()
            .join("project/target/dependency/.aider.chat.history.md");
        let mut too_deep = dir.path().to_path_buf();
        for i in 0..(MAX_IMPORT_DEPTH + 2) {
            too_deep = too_deep.join(format!("d{i}"));
        }
        let too_deep = too_deep.join(".aider.chat.history.md");

        std::fs::create_dir_all(visible.parent().expect("visible parent"))
            .expect("create visible parent");
        std::fs::create_dir_all(ignored.parent().expect("ignored parent"))
            .expect("create ignored parent");
        std::fs::create_dir_all(too_deep.parent().expect("deep parent"))
            .expect("create deep parent");
        std::fs::write(&visible, "#### visible\n\n> answer\n").expect("write visible");
        std::fs::write(&ignored, "#### ignored\n\n> answer\n").expect("write ignored");
        std::fs::write(&too_deep, "#### deep\n\n> answer\n").expect("write deep");

        let (files, walk_errors) = find_aider_history_files(dir.path(), None)
            .await
            .expect("walk succeeds");
        assert_eq!(files, vec![visible]);
        assert!(walk_errors.is_empty());
    }

    #[tokio::test]
    async fn import_walk_returns_a_stable_sorted_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["zeta", "alpha", "middle"] {
            let path = dir.path().join(name).join(".aider.chat.history.md");
            std::fs::create_dir_all(path.parent().expect("history parent"))
                .expect("create history parent");
            std::fs::write(path, "#### question\n\n> answer\n").expect("write history");
        }

        let (files, walk_errors) = find_aider_history_files(dir.path(), Some(2))
            .await
            .expect("walk succeeds");
        assert_eq!(files.len(), 2);
        assert!(files[0] < files[1]);
        assert!(walk_errors.is_empty());
    }

    /// The Aider connector may only scan a directory inside HOME
    /// (terraphim-clients#397).
    ///
    /// The rule is a pure function of the two paths, so it can be asserted
    /// without touching the process environment (mutating it is `unsafe`).
    #[test]
    fn the_cwd_is_only_scannable_inside_home() {
        // An outer directory so that the "leaves HOME" case can be created
        // without writing outside the test's own tree.
        let outer = tempfile::tempdir().expect("tempdir");
        let home = outer.path().join("home");
        let project = home.join("code/project");
        std::fs::create_dir_all(&project).expect("create project dir");
        let elsewhere = outer.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("create elsewhere dir");

        assert!(
            is_inside_home(&project, &home),
            "a project inside HOME must stay scannable"
        );
        assert!(
            is_inside_home(&home, &home),
            "HOME itself must stay scannable"
        );
        assert!(
            !is_inside_home(&elsewhere, &home),
            "a directory outside HOME must not be scanned"
        );

        // A path that leaves HOME again is outside it.
        let leaving = home.join("../elsewhere");
        assert!(
            !is_inside_home(&leaving, &home),
            "a path that leaves HOME must not be scanned"
        );
    }

    // Cass-parity hermetic import test (issue #152): history file in a
    // tempdir via ImportOptions.path (CWD-scoped detection is bounded by
    // MAX_DETECT_DEPTH; the import path override bypasses CWD entirely).
    #[tokio::test]
    async fn test_import_from_tempdir_history_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".aider.chat.history.md"),
            "#### how to parse

> use the parser

#### second

> answer two
",
        )
        .unwrap();

        let connector = AiderConnector;
        let options = ImportOptions::default().with_path(dir.path().to_path_buf());
        let sessions = connector.import(&options).await.unwrap();

        assert_eq!(sessions.len(), 1, "one history file -> one session");
        assert!(sessions[0].messages.len() >= 2);
        assert_eq!(sessions[0].messages[0].role, MessageRole::User);
        assert!(sessions[0].messages[0].content.contains("how to parse"));
    }
}
