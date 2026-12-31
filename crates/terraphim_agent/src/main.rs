use std::io;

use anyhow::{Context, Result};
use clap::Parser;
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Modifier, Style},
    text::Line,
    widgets::{List, ListItem, Paragraph},
};
use serde::Serialize;
#[cfg(feature = "repl")]
use terraphim_agent::repl;
use terraphim_agent::{
    cache_export, cache_flush, guard_patterns, learnings, onboarding, robot, tui_backend,
};
use terraphim_persistence::Persistable;
use tokio::runtime::Runtime;

mod agenda;
mod cli_helpers;
mod cli_schema;
mod decisions;
mod learn_command;
#[path = "librarian/host_cli.rs"]
mod librarian_cli;
mod linked_task;
mod listener;
mod memory_command;
mod robot_dispatch;
mod role_search;
#[cfg(feature = "server")]
mod server_command;
mod shell_dispatch;
#[cfg(feature = "repl-sessions")]
mod thread_command;

use cli_helpers::*;
use cli_schema::*;
use robot_dispatch::*;

// Robot mode and forgiving CLI - always available

// Learning capture for failed commands

// KG-based command validation for PreToolUse hook pipeline
mod kg_validation;

// Native judge subcommand scaffolding (Refs #192): ModelFamily map and
// generator-aware tier resolution (Refs #193). The full judge subcommand,
// panel/escalation modes, and LLM dispatch are follow-on slices in #192.
mod judge;

#[cfg(feature = "server")]
use terraphim_agent::client::ApiClient;
use terraphim_agent::service::{TuiService, checklist_names};
use terraphim_types::{Document, Layer, NormalizedTermValue, RoleName, SearchQuery};
use terraphim_update::{TerraphimUpdater, UpdaterConfig};

/// Show helpful usage information when run without a TTY
fn show_usage_info() {
    println!("Terraphim AI Agent v{}", env!("CARGO_PKG_VERSION"));
    println!();
    println!("Interactive Modes (requires TTY):");
    println!("  terraphim-agent              # Start fullscreen TUI (requires running server)");
    println!("  terraphim-agent repl         # Start REPL (offline-capable by default)");
    println!("  terraphim-agent repl --server # Start REPL in server mode");
    println!();
    println!("Common Commands:");
    println!("  search <query>               # Search documents (offline-capable by default)");
    println!("  roles list                   # List available roles");
    println!("  config show                  # Show configuration");
    println!("  replace <text>               # Replace terms using thesaurus");
    println!("  validate <text>              # Validate against knowledge graph");
    println!();
    println!("For more information:");
    println!("  terraphim-agent --help       # Show full help");
    println!("  terraphim-agent help         # Show command-specific help");
}

#[cfg(feature = "server")]
fn resolve_tui_server_url(explicit: Option<&str>) -> String {
    let env_server = std::env::var("TERRAPHIM_SERVER").ok();
    resolve_tui_server_url_with_env(explicit, env_server.as_deref())
}

#[cfg(feature = "server")]
fn resolve_tui_server_url_with_env(explicit: Option<&str>, env_server: Option<&str>) -> String {
    explicit
        .map(ToOwned::to_owned)
        .or_else(|| env_server.map(ToOwned::to_owned))
        .unwrap_or_else(|| "http://localhost:8000".to_string())
}

#[cfg(feature = "server")]
fn tui_server_requirement_error(url: &str, cause: &anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!(
        "Fullscreen TUI requires a running Terraphim server at {}. \
         Start terraphim_server or use offline mode with `terraphim-agent repl`. \
         Connection error: {}",
        url,
        cause
    )
}

#[cfg(feature = "server")]
fn ensure_tui_server_reachable(
    runtime: &tokio::runtime::Runtime,
    api: &ApiClient,
    url: &str,
) -> Result<()> {
    runtime
        .block_on(api.health())
        .map_err(|err| tui_server_requirement_error(url, &err))
}

#[derive(Debug, Clone, PartialEq)]
enum ViewMode {
    Search,
    ResultDetail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TuiAction {
    None,
    Quit,
    SearchOrOpen,
    MoveUp,
    MoveDown,
    Autocomplete,
    SwitchRole,
    SummarizeSelection,
    SummarizeDetail,
    Backspace,
    InsertChar(char),
    BackToSearch,
}

#[cfg(test)]
fn key_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn map_search_key_event(event: KeyEvent) -> TuiAction {
    match (event.code, event.modifiers) {
        (KeyCode::Char('q'), KeyModifiers::CONTROL) => TuiAction::Quit,
        (KeyCode::Esc, KeyModifiers::NONE) => TuiAction::Quit,
        (KeyCode::Enter, KeyModifiers::NONE) => TuiAction::SearchOrOpen,
        (KeyCode::Up, KeyModifiers::NONE) => TuiAction::MoveUp,
        (KeyCode::Down, KeyModifiers::NONE) => TuiAction::MoveDown,
        (KeyCode::Tab, KeyModifiers::NONE) => TuiAction::Autocomplete,
        (KeyCode::Char('r'), KeyModifiers::CONTROL) => TuiAction::SwitchRole,
        (KeyCode::Char('s'), KeyModifiers::CONTROL) => TuiAction::SummarizeSelection,
        (KeyCode::Backspace, KeyModifiers::NONE) => TuiAction::Backspace,
        (KeyCode::Char(c), KeyModifiers::NONE) => TuiAction::InsertChar(c),
        _ => TuiAction::None,
    }
}

fn map_detail_key_event(event: KeyEvent) -> TuiAction {
    match (event.code, event.modifiers) {
        (KeyCode::Esc, KeyModifiers::NONE) => TuiAction::BackToSearch,
        (KeyCode::Char('q'), KeyModifiers::CONTROL) => TuiAction::Quit,
        (KeyCode::Char('s'), KeyModifiers::CONTROL) => TuiAction::SummarizeDetail,
        _ => TuiAction::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_search_key_event_allows_plain_letters() {
        assert_eq!(
            map_search_key_event(key_event(KeyCode::Char('s'), KeyModifiers::NONE)),
            TuiAction::InsertChar('s')
        );
        assert_eq!(
            map_search_key_event(key_event(KeyCode::Char('r'), KeyModifiers::NONE)),
            TuiAction::InsertChar('r')
        );
        // 'q' should also be typeable now
        assert_eq!(
            map_search_key_event(key_event(KeyCode::Char('q'), KeyModifiers::NONE)),
            TuiAction::InsertChar('q')
        );
    }

    #[test]
    fn map_search_key_event_ctrl_shortcuts() {
        assert_eq!(
            map_search_key_event(key_event(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            TuiAction::SummarizeSelection
        );
        assert_eq!(
            map_search_key_event(key_event(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            TuiAction::SwitchRole
        );
        // Ctrl+q quits
        assert_eq!(
            map_search_key_event(key_event(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            TuiAction::Quit
        );
        // Esc also quits in search mode
        assert_eq!(
            map_search_key_event(key_event(KeyCode::Esc, KeyModifiers::NONE)),
            TuiAction::Quit
        );
    }

    #[test]
    fn map_detail_key_event_ctrl_s_summarizes() {
        assert_eq!(
            map_detail_key_event(key_event(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            TuiAction::SummarizeDetail
        );
        assert_eq!(
            map_detail_key_event(key_event(KeyCode::Char('s'), KeyModifiers::NONE)),
            TuiAction::None
        );
    }

    #[test]
    fn map_detail_key_event_ctrl_q_quits() {
        // Ctrl+q quits in detail mode
        assert_eq!(
            map_detail_key_event(key_event(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            TuiAction::Quit
        );
        // Plain 'q' does nothing (no typing in detail mode)
        assert_eq!(
            map_detail_key_event(key_event(KeyCode::Char('q'), KeyModifiers::NONE)),
            TuiAction::None
        );
        // Esc goes back to search, not quit
        assert_eq!(
            map_detail_key_event(key_event(KeyCode::Esc, KeyModifiers::NONE)),
            TuiAction::BackToSearch
        );
    }

    #[test]
    fn resolve_tui_server_url_uses_explicit_then_env_then_default() {
        let explicit = resolve_tui_server_url_with_env(Some("http://explicit:9000"), None);
        assert_eq!(explicit, "http://explicit:9000");

        let from_env = resolve_tui_server_url_with_env(None, Some("http://env:7000"));
        assert_eq!(from_env, "http://env:7000");

        let defaulted = resolve_tui_server_url_with_env(None, None);
        assert_eq!(defaulted, "http://localhost:8000");
    }

    #[test]
    fn tui_server_requirement_error_mentions_repl_fallback() {
        let cause = anyhow::anyhow!("connect error");
        let err = tui_server_requirement_error("http://localhost:8000", &cause);
        let msg = err.to_string();
        assert!(msg.contains("Fullscreen TUI requires a running Terraphim server"));
        assert!(msg.contains("terraphim-agent repl"));
        assert!(msg.contains("http://localhost:8000"));
    }

    #[test]
    fn session_expand_output_serialises_to_json() {
        use session_output::{ExpandedMessage, SessionExpandOutput};
        let payload = SessionExpandOutput {
            id: "sess-abc".to_string(),
            title: Some("My session".to_string()),
            message_count: 2,
            messages: vec![
                ExpandedMessage {
                    idx: 0,
                    role: "user".to_string(),
                    content: "hello".to_string(),
                },
                ExpandedMessage {
                    idx: 1,
                    role: "assistant".to_string(),
                    content: "world".to_string(),
                },
            ],
        };
        let json = serde_json::to_string(&payload).expect("serialisation failed");
        assert!(json.contains("sess-abc"));
        assert!(json.contains("My session"));
        assert!(json.contains("hello"));
        assert!(json.contains("world"));
        assert!(json.contains("\"idx\":0"));
        assert!(json.contains("\"idx\":1"));
    }

    #[test]
    fn session_expand_output_no_title_serialises() {
        use session_output::{ExpandedMessage, SessionExpandOutput};
        let payload = SessionExpandOutput {
            id: "sess-xyz".to_string(),
            title: None,
            message_count: 1,
            messages: vec![ExpandedMessage {
                idx: 0,
                role: "user".to_string(),
                content: "test".to_string(),
            }],
        };
        let json = serde_json::to_string(&payload).expect("serialisation failed");
        assert!(json.contains("sess-xyz"));
        assert!(
            json.contains("null") || !json.contains("\"title\"") || json.contains("\"title\":null")
        );
    }

    #[test]
    #[cfg(feature = "repl-sessions")]
    fn human_session_summaries_include_expandable_id() {
        use terraphim_sessions::{Message, MessageRole, Session, SessionMetadata};

        let session = Session {
            id: "codex:session-123".to_string(),
            source: "codex".to_string(),
            external_id: "session-123".to_string(),
            title: Some("Investigate search".to_string()),
            source_path: std::path::PathBuf::from("session.jsonl"),
            started_at: None,
            ended_at: None,
            messages: vec![Message::text(0, MessageRole::User, "hello")],
            metadata: SessionMetadata::default(),
        };

        let list_line = human_session_list_line(&session);
        let search_line = human_session_search_line(&session);
        assert!(list_line.contains("[codex:session-123]"));
        assert!(search_line.contains("[codex:session-123]"));
        assert!(list_line.contains("1 messages"));
    }
}

#[derive(clap::ValueEnum, Debug, Clone, Default)]
pub(crate) enum RobotFormat {
    #[default]
    Json,
    Table,
    Minimal,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CommandOutputConfig {
    mode: CommandOutputMode,
    robot: bool,
}

impl CommandOutputConfig {
    fn is_machine_readable(self) -> bool {
        self.robot || !matches!(self.mode, CommandOutputMode::Human)
    }
}

fn resolve_output_config(robot: bool, format: OutputFormat) -> CommandOutputConfig {
    let mode = match format {
        OutputFormat::Human => {
            if robot {
                CommandOutputMode::Json
            } else {
                CommandOutputMode::Human
            }
        }
        OutputFormat::Json => CommandOutputMode::Json,
        OutputFormat::JsonCompact => CommandOutputMode::JsonCompact,
    };
    CommandOutputConfig { mode, robot }
}

/// Get the session cache file path
#[cfg(feature = "repl-sessions")]
fn get_session_cache_path() -> std::path::PathBuf {
    let cache_dir = std::env::var_os("TERRAPHIM_SESSIONS_CACHE_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            dirs::cache_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join("terraphim-agent")
        });
    cache_dir.join("sessions.json")
}

#[cfg(feature = "repl-sessions")]
mod session_output {
    use serde::Serialize;

    #[derive(Debug, Serialize)]
    pub struct SourcesOutput {
        pub count: usize,
        pub sources: Vec<SourceEntry>,
    }

    #[derive(Debug, Serialize)]
    pub struct SourceEntry {
        pub id: String,
        pub name: Option<String>,
        pub available: bool,
    }

    #[derive(Debug, Serialize)]
    pub struct SessionListOutput {
        pub total: usize,
        pub shown: usize,
        pub sessions: Vec<SessionEntry>,
    }

    #[derive(Debug, Serialize)]
    pub struct SessionEntry {
        pub id: String,
        pub title: Option<String>,
        pub message_count: usize,
        pub source: String,
    }

    #[derive(Debug, Serialize)]
    pub struct SessionSearchOutput {
        pub query: String,
        pub total: usize,
        pub shown: usize,
        pub sessions: Vec<SessionSearchEntry>,
    }

    #[derive(Debug, Serialize)]
    pub struct SessionSearchEntry {
        pub id: String,
        pub title: Option<String>,
        pub message_count: usize,
        pub preview: Option<String>,
    }

    #[derive(Debug, Serialize)]
    pub struct SessionStatsOutput {
        pub total_sessions: usize,
        pub total_messages: usize,
        pub total_user_messages: usize,
        pub total_assistant_messages: usize,
        pub by_source: std::collections::HashMap<String, usize>,
    }

    #[derive(Debug, Serialize)]
    pub struct SessionExpandOutput {
        pub id: String,
        pub title: Option<String>,
        pub message_count: usize,
        pub messages: Vec<ExpandedMessage>,
    }

    #[derive(Debug, Serialize)]
    pub struct ExpandedMessage {
        pub idx: usize,
        pub role: String,
        pub content: String,
    }
}

#[cfg(feature = "repl-sessions")]
fn human_session_list_line(session: &terraphim_sessions::Session) -> String {
    let title = session.title.as_deref().unwrap_or("(untitled)");
    format!(
        "  - {} [{}] ({} messages)",
        title,
        session.id,
        session.message_count()
    )
}

#[cfg(feature = "repl-sessions")]
fn human_session_search_line(session: &terraphim_sessions::Session) -> String {
    let title = session.title.as_deref().unwrap_or("(untitled)");
    format!("  - {} [{}]", title, session.id)
}

fn print_json_output<T: Serialize>(value: &T, mode: CommandOutputMode) -> Result<()> {
    let out = match mode {
        CommandOutputMode::Human => serde_json::to_string_pretty(value)?,
        CommandOutputMode::Json => serde_json::to_string_pretty(value)?,
        CommandOutputMode::JsonCompact => serde_json::to_string(value)?,
    };
    println!("{}", out);
    Ok(())
}

fn run_folder_search(
    folder: &std::path::Path,
    query: &str,
    limit: usize,
    fail_on_empty: bool,
    output: CommandOutputConfig,
) -> Result<()> {
    #[derive(Serialize)]
    struct FolderData<'a> {
        scope: &'static str,
        folder: &'a std::path::Path,
        #[serde(flatten)]
        result: &'a terraphim_grep::FolderSearchResult,
    }

    let start = std::time::Instant::now();
    let result = terraphim_grep::search_folder(folder, query, limit)?;
    if output.is_machine_readable() {
        let data = FolderData {
            scope: "folder",
            folder,
            result: &result,
        };
        let meta = robot::ResponseMeta::new("search")
            .with_query(query)
            .with_elapsed(start.elapsed().as_millis() as u64);
        print_json_output(&robot::RobotResponse::success(data, meta), output.mode)?;
    } else {
        for hit in &result.chunks {
            if let Some(line) = hit.line_start {
                println!("{}:{}: {}", hit.source, line, hit.content);
            }
        }
        if result.chunks.is_empty() {
            println!("No matching passages.");
        }
        if result.partial {
            println!("More matches are available. Increase --limit to see them.");
        }
    }
    if result.chunks.is_empty() && fail_on_empty {
        std::process::exit(robot::exit_codes::ExitCode::ErrorNotFound.code().into());
    }
    Ok(())
}

fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let args: Vec<String> = std::env::args().collect();
    let corrected_args = apply_forgiving_parsing(&args);
    let cli = Cli::parse_from(corrected_args);
    if let Some(Command::LinkedTask(command)) = &cli.command {
        anyhow::ensure!(!cli.server, "linked-task uses the local workspace");
        let format = resolve_output_config(cli.robot, cli.format.clone());
        return linked_task::run(command, format.is_machine_readable());
    }
    if let Some(Command::Librarian(command)) = &cli.command {
        return librarian_cli::run(command, cli.server, cli.robot, &cli.format);
    }

    let output = resolve_output_config(cli.robot, cli.format.clone());

    #[cfg(feature = "repl-sessions")]
    if let Some(Command::Thread { sub }) = &cli.command {
        let result = if cli.server {
            Err(anyhow::anyhow!("thread uses the local Git worktree"))
        } else {
            Runtime::new()?.block_on(thread_command::run(sub, output))
        };
        if let Err(error) = result {
            emit_robot_error_and_exit(&error, classify_error(&error), cli.robot, &cli.format);
        }
        return Ok(());
    }

    if let Some(Command::Agenda { sub }) = &cli.command {
        if let Err(error) = agenda::run(sub.as_ref(), output) {
            emit_robot_error_and_exit(&error, classify_error(&error), cli.robot, &cli.format);
        }
        return Ok(());
    }

    if let Some(Command::Search {
        query,
        folder: Some(folder),
        limit,
        fail_on_empty,
        ..
    }) = &cli.command
    {
        use robot::exit_codes::ExitCode;

        if cli.server {
            emit_robot_error_and_exit(
                &anyhow::anyhow!("--folder searches local files and conflicts with --server"),
                ExitCode::ErrorUsage,
                cli.robot,
                &cli.format,
            );
        }
        // Keep local passage retrieval independent of the updater, role configuration and server.
        if let Err(error) = run_folder_search(folder, query, *limit, *fail_on_empty, output) {
            let code = if error.is::<terraphim_grep::FolderSearchArgumentError>() {
                ExitCode::ErrorUsage
            } else {
                ExitCode::ErrorGeneral
            };
            emit_robot_error_and_exit(&error, code, cli.robot, &cli.format);
        }
        return Ok(());
    }

    if let Some(Command::Decisions {
        repo,
        issue_id,
        action,
    }) = &cli.command
    {
        let result = Runtime::new()?.block_on(decisions::run(repo, *issue_id, action, output));
        if let Err(error) = result {
            emit_robot_error_and_exit(
                &error,
                robot::exit_codes::ExitCode::ErrorGeneral,
                cli.robot,
                &cli.format,
            );
        }
        return Ok(());
    }

    // Check for updates on startup without delaying the command (#608).
    // The check runs on its own thread with its own runtime and is never
    // joined: the command proceeds at once, and if the process finishes
    // first the check is simply dropped. It used to `block_on` here, which
    // held every command for the whole fetch (ureq, 15s per attempt, three
    // attempts, then a GitHub fallback). Explicit `check-update` / `update`
    // commands skip it and make their own request. `TERRAPHIM_SKIP_UPDATE_CHECK=1` turns the
    // startup check off entirely (tests and offline use).
    // Zero-network under a package-managed install (Gitea #247) is enforced
    // inside `TerraphimUpdater::check_update()` itself (a stable,
    // already-published `terraphim_update` signature), not here: this
    // production source must keep compiling against the currently published
    // `terraphim_update` (which predates pacman-awareness), so it cannot
    // reference `terraphim_update::policy` to pre-empt the call -- see the
    // packaged-install regression test in
    // `tests/packaged_install_graph_regression.rs`.
    // `check-update` and `update` do the work themselves; a second, background
    // check would only duplicate the request.
    let explicit_update = matches!(
        cli.command,
        Some(Command::CheckUpdate) | Some(Command::Update)
    );
    if !explicit_update
        && startup_update_check_enabled(
            std::env::var("TERRAPHIM_SKIP_UPDATE_CHECK").ok().as_deref(),
        )
    {
        std::thread::spawn(|| {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async {
                let config =
                    UpdaterConfig::new("terraphim-agent").with_version(env!("CARGO_PKG_VERSION"));
                let updater = TerraphimUpdater::new(config);
                if let Err(e) = updater.check_update().await {
                    log::debug!("Update check failed: {}", e);
                }
            });
        });
    }

    match cli.command {
        Some(Command::Interactive) | None => {
            // Check if we're in a TTY for interactive mode (both stdout and stdin required)
            use std::io::IsTerminal;
            if !std::io::stdout().is_terminal() {
                show_usage_info();
                std::process::exit(0);
            }

            if !std::io::stdin().is_terminal() {
                show_usage_info();
                std::process::exit(0);
            }

            #[cfg(feature = "server")]
            {
                if cli.server {
                    run_tui_server_mode(&cli.server_url, cli.transparent)
                } else {
                    run_tui_offline_mode(cli.transparent)
                }
            }
            #[cfg(not(feature = "server"))]
            {
                if cli.server {
                    eprintln!(
                        "TUI server mode requires the 'server' feature. Use offline mode instead."
                    );
                    return Err(anyhow::anyhow!("TUI server mode requires server feature"));
                }
                run_tui_offline_mode(cli.transparent)
            }
        }

        #[cfg(feature = "repl")]
        Some(Command::Repl { server, .. }) => {
            let rt = Runtime::new()?;
            #[cfg(feature = "server")]
            {
                if server {
                    return rt.block_on(repl::run_repl_server_mode("http://localhost:8000"));
                }
            }
            #[cfg(not(feature = "server"))]
            {
                if server {
                    eprintln!(
                        "REPL server mode requires the 'server' feature. Starting in offline mode instead."
                    );
                }
            }
            rt.block_on(repl::run_repl_offline_mode())
        }

        Some(Command::Listen {
            identity,
            config,
            server,
        }) => {
            // Listen mode is offline-only - reject --server flag
            if server {
                eprintln!("error: listen mode does not support --server flag");
                eprintln!("The listener runs in offline mode only.");
                std::process::exit(2);
            }
            let identity = match identity {
                Some(id) => id,
                None => {
                    eprintln!("error: --identity is required for listen mode");
                    std::process::exit(2);
                }
            };
            let listener_config = match config.as_deref() {
                Some(path) => listener::ListenerConfig::load_from_path(path)?,
                None => listener::ListenerConfig::for_identity(identity.clone()),
            };
            listener_config.validate()?;
            println!("listener would start with identity: {}", identity);
            println!(
                "resolved Gitea login: {}",
                listener_config.identity.resolved_gitea_login()
            );
            println!("poll interval: {}s", listener_config.poll_interval_secs);
            if listener_config.gitea.is_none() {
                println!("listener config has no Gitea connection; discovery only");
                return Ok(());
            }
            // Independent of the startup-update-check Runtime above: the
            // Listen command needs its own.
            let rt = Runtime::new()?;
            rt.block_on(listener::run_listener(listener_config))
        }
        Some(Command::Robot { sub }) => {
            handle_robot_command(sub)?;
            Ok(())
        }
        Some(command) => {
            let rt = Runtime::new()?;
            let robot_mode = cli.robot;
            let output_format = cli.format.clone();
            #[cfg(feature = "server")]
            {
                if cli.server {
                    let result = rt.block_on(server_command::run_server_command(
                        command,
                        &cli.server_url,
                        output,
                    ));
                    if let Err(ref e) = result {
                        let code = classify_error(e);
                        emit_robot_error_and_exit(e, code, robot_mode, &output_format);
                    }
                    return result;
                }
            }
            let result = rt.block_on(run_offline_command(command, output, cli.config));
            if let Err(ref e) = result {
                let code = classify_error(e);
                emit_robot_error_and_exit(e, code, robot_mode, &output_format);
            }
            result
        }
    }
}
fn run_tui_offline_mode(transparent: bool) -> Result<()> {
    // Fullscreen TUI mode requires a running server.
    // For offline operation, use `terraphim-agent repl`.
    run_tui(None, transparent)
}

fn run_tui_server_mode(server_url: &str, transparent: bool) -> Result<()> {
    run_tui(Some(server_url.to_string()), transparent)
}

/// Stateless config validation -- runs before TuiService initialization.
/// Shows config sources, paths, and what would be loaded.
async fn run_config_validate() -> Result<()> {
    use terraphim_settings::DeviceSettings;

    println!("== Device Settings ==");
    let ds = match DeviceSettings::load_from_env_and_file(None) {
        Ok(s) => {
            let config_path = DeviceSettings::default_config_path();
            println!("  settings.toml: {}/settings.toml", config_path.display());
            println!("  server_hostname: {}", s.server_hostname);
            println!("  api_endpoint: {}", s.api_endpoint);
            println!("  default_data_path: {}", s.default_data_path);
            println!("  profiles: {:?}", s.profiles.keys().collect::<Vec<_>>());
            s
        }
        Err(e) => {
            println!("  FAILED to load: {:?}", e);
            println!("  Would use embedded defaults");
            DeviceSettings::default_embedded()
        }
    };

    println!();
    println!("== Role Configuration ==");
    match &ds.role_config {
        Some(path) => {
            let expanded = terraphim_config::expand_path(path);
            println!("  role_config: {} (expanded: {})", path, expanded.display());
            if expanded.exists() {
                match terraphim_config::Config::load_from_json_file(path) {
                    Ok(config) => {
                        println!("  Status: OK - loaded {} role(s)", config.roles.len());
                        for (name, role) in &config.roles {
                            println!("    - {} (shortname: {:?})", name, role.shortname);
                        }
                        println!("  default_role in file: {}", config.default_role);
                        println!("  selected_role in file: {}", config.selected_role);
                    }
                    Err(e) => {
                        println!("  Status: PARSE ERROR - {:?}", e);
                    }
                }
            } else {
                println!("  Status: FILE NOT FOUND at {}", expanded.display());
            }
        }
        None => {
            println!("  role_config: not set (using persistence/embedded defaults)");
        }
    }

    if let Some(ref role) = ds.default_role {
        println!("  default_role override: {}", role);
    }

    println!();
    println!("== Persistence ==");
    match terraphim_config::ConfigBuilder::new_with_id(terraphim_config::ConfigId::Embedded).build()
    {
        Ok(mut config) => match config.load().await {
            Ok(persisted) => {
                println!(
                    "  Persisted config found with {} role(s):",
                    persisted.roles.len()
                );
                for (name, role) in &persisted.roles {
                    println!("    - {} (shortname: {:?})", name, role.shortname);
                }
                println!("  selected_role: {}", persisted.selected_role);
            }
            Err(_) => {
                println!("  No persisted config found (first run or empty)");
            }
        },
        Err(e) => {
            println!("  Failed to check persistence: {:?}", e);
        }
    }

    println!();
    println!("== Summary ==");
    if ds.role_config.is_some() {
        println!("  Config source: role_config in settings.toml (bootstrap-then-persistence)");
    } else {
        println!("  Config source: persistence layer or embedded defaults");
    }

    Ok(())
}

struct GuardArgs<'a> {
    command: &'a Option<String>,
    json: bool,
    fail_open: bool,
    guard_thesaurus: &'a Option<String>,
    guard_allowlist: &'a Option<String>,
    explain: bool,
}

async fn handle_guard_command(args: &GuardArgs<'_>) -> Result<()> {
    let input_command = match args.command {
        Some(c) => c.clone(),
        None => {
            use std::io::Read;
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            buffer.trim().to_string()
        }
    };

    let guard = match (args.guard_thesaurus, args.guard_allowlist) {
        (Some(thesaurus_path), Some(allowlist_path)) => {
            let destructive_json = std::fs::read_to_string(thesaurus_path)?;
            let allowlist_json = std::fs::read_to_string(allowlist_path)?;
            guard_patterns::CommandGuard::from_json(&destructive_json, &allowlist_json, None)
                .map_err(|e| anyhow::anyhow!("Failed to load custom guard thesauruses: {}", e))?
        }
        (Some(thesaurus_path), None) => {
            let destructive_json = std::fs::read_to_string(thesaurus_path)?;
            guard_patterns::CommandGuard::from_json(
                &destructive_json,
                guard_patterns::CommandGuard::default_allowlist_json(),
                None,
            )
            .map_err(|e| anyhow::anyhow!("Failed to load custom guard thesaurus: {}", e))?
        }
        (None, Some(allowlist_path)) => {
            let allowlist_json = std::fs::read_to_string(allowlist_path)?;
            guard_patterns::CommandGuard::from_json(
                guard_patterns::CommandGuard::default_destructive_json(),
                &allowlist_json,
                None,
            )
            .map_err(|e| anyhow::anyhow!("Failed to load custom guard allowlist: {}", e))?
        }
        (None, None) => guard_patterns::CommandGuard::new(),
    }
    .with_op_inject_only(guard_patterns::op_inject_only_from_env());
    let result = guard.check(&input_command);

    if args.explain {
        // Recompute the trace so we can show the per-stage path even
        // when the final decision came from a short-circuit. The trace
        // shares the same matchers as `check`, so this is a second
        // walk over the same inputs (cheap: a `Vec<4>` plus three
        // Aho-Corasick matches).
        let trace = guard.check_with_trace(&input_command);
        trace.print(args.json)?;
        // Still respect the normal exit-code semantics when --explain is on
        // so scripts can use `--explain --fail-on-empty` style gating.
        if trace.result.decision == guard_patterns::GuardDecision::Block && !args.fail_open {
            std::process::exit(1);
        }
        return Ok(());
    }

    if args.json {
        println!("{}", serde_json::to_string(&result)?);
    } else if result.decision == guard_patterns::GuardDecision::Block
        && let Some(reason) = &result.reason
    {
        eprintln!("BLOCKED: {}", reason);
        if !args.fail_open {
            std::process::exit(1);
        }
    }
    // If allowed, no output in non-JSON mode (silent success)
    Ok(())
}

/// The result of running an `update` (`check_and_update`) call, decoupled
/// from the actual `println!`/`std::process::exit` side effects so the
/// decision is testable with an injected [`TerraphimUpdater`] and doesn't
/// require spawning a subprocess.
#[derive(Debug)]
pub(crate) enum UpdateCommandOutcome {
    /// Update completed (or determined not needed): caller should print the
    /// status and exit 0. Current, unchanged behavior. Holds the legacy
    /// `UpdateStatus` variants only (Gitea #247 packaged-install
    /// regression) -- `classify_update_status` never puts a
    /// `PackageManaged` value here.
    Applied(terraphim_update::UpdateStatus),
    /// A refusal: package-managed (Gitea #247, when linked against a
    /// pacman-aware `terraphim_update`) or -- fail-closed -- any other
    /// `UpdateStatus` this crate doesn't recognize by name. Caller should
    /// print `message` and exit 1 -- the existing generic failure code,
    /// reused deliberately: Gitea #181 owns the final stable exit-code
    /// taxonomy, this does not invent a new one.
    PackageManagedRefusal { message: String },
    /// The update failed for a reason unrelated to package management.
    /// Caller should print `message` and exit 1. Current, unchanged
    /// behavior.
    Failed { message: String },
}

/// Classify a completed `check_and_update()` status into an
/// [`UpdateCommandOutcome`].
///
/// Semver-compatible by construction (Gitea #247 packaged-install
/// regression: `cargo install terraphim_agent` resolves the currently
/// *published* `terraphim_update`, which predates the `PackageManaged`
/// variant and the `policy` module entirely). Only the legacy `UpdateStatus`
/// variants (`Updated`, `UpToDate`, `Available`, `Failed`) are matched by
/// name; everything else falls through a fail-closed `other` arm that
/// renders guidance via `Display` instead of naming the variant. With the
/// workspace-local, pacman-aware `terraphim_update` that arm is exactly
/// `PackageManaged` (and its `Display` impl embeds the stable
/// `sudo pacman -Syu` guidance); with the published `terraphim_update` the
/// arm is simply unreachable. This keeps this file's production source
/// compiling against the published crate while still refusing correctly at
/// runtime once the linked updater understands pacman-managed installs.
/// The startup update check runs unless `TERRAPHIM_SKIP_UPDATE_CHECK` is
/// `1` or `true` (#608).
fn startup_update_check_enabled(skip: Option<&str>) -> bool {
    !matches!(skip.map(str::trim), Some("1") | Some("true"))
}

fn classify_update_status(status: terraphim_update::UpdateStatus) -> UpdateCommandOutcome {
    match status {
        terraphim_update::UpdateStatus::Updated { .. }
        | terraphim_update::UpdateStatus::UpToDate(_)
        | terraphim_update::UpdateStatus::Available { .. } => UpdateCommandOutcome::Applied(status),
        terraphim_update::UpdateStatus::Failed(message) => UpdateCommandOutcome::Failed { message },
        other => UpdateCommandOutcome::PackageManagedRefusal {
            message: format!("terraphim-agent update was refused: {other}"),
        },
    }
}

/// Run `check_and_update()` on `updater` and classify the result via
/// [`classify_update_status`].
pub(crate) async fn classify_update_result(updater: &TerraphimUpdater) -> UpdateCommandOutcome {
    match updater.check_and_update().await {
        Ok(status) => classify_update_status(status),
        Err(e) => UpdateCommandOutcome::Failed {
            message: e.to_string(),
        },
    }
}

async fn handle_check_update_command() -> Result<()> {
    println!("Checking for terraphim-agent updates...");
    let config = UpdaterConfig::new("terraphim-agent").with_version(env!("CARGO_PKG_VERSION"));
    let updater = TerraphimUpdater::new(config);
    match updater.check_update().await {
        Ok(status) => {
            println!("{}", status);
            Ok(())
        }
        Err(e) => {
            eprintln!("Failed to check for updates: {}", e);
            std::process::exit(1);
        }
    }
}

async fn handle_update_command() -> Result<()> {
    println!("Updating terraphim-agent...");
    let config = UpdaterConfig::new("terraphim-agent").with_version(env!("CARGO_PKG_VERSION"));
    let updater = TerraphimUpdater::new(config);
    match classify_update_result(&updater).await {
        UpdateCommandOutcome::Applied(status) => {
            println!("{}", status);
            Ok(())
        }
        UpdateCommandOutcome::PackageManagedRefusal { message } => {
            eprintln!("{}", message);
            std::process::exit(1);
        }
        UpdateCommandOutcome::Failed { message } => {
            eprintln!("Update failed: {}", message);
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod managed_mode_tests {
    use super::*;
    use terraphim_update::policy::{PackageManager, UpdatePolicy};

    fn package_managed_updater() -> TerraphimUpdater {
        let config = UpdaterConfig::new("terraphim-agent-managed-mode-test").with_policy(
            UpdatePolicy::PackageManaged {
                manager: PackageManager::Pacman,
                update_command: "sudo pacman -Syu".to_string(),
            },
        );
        TerraphimUpdater::new(config)
    }

    #[tokio::test]
    async fn classify_update_result_refuses_when_package_managed() {
        let updater = package_managed_updater();
        match classify_update_result(&updater).await {
            UpdateCommandOutcome::PackageManagedRefusal { message } => {
                assert!(
                    message.contains("sudo pacman -Syu"),
                    "refusal message missing update command: {message}"
                );
            }
            other => panic!("expected PackageManagedRefusal, got {other:?}"),
        }
    }

    /// Control: the fail-closed fallback in `classify_update_status` must
    /// not swallow the legacy, semver-stable variants -- only the unnamed
    /// ("new-to-this-crate") ones route through the refusal arm.
    #[test]
    fn startup_update_check_runs_unless_switched_off() {
        assert!(startup_update_check_enabled(None));
        assert!(startup_update_check_enabled(Some("0")));
        assert!(startup_update_check_enabled(Some("")));
        assert!(!startup_update_check_enabled(Some("1")));
        assert!(!startup_update_check_enabled(Some("true")));
        assert!(!startup_update_check_enabled(Some(" 1 ")));
    }

    #[test]
    fn classify_update_status_reports_up_to_date_as_applied() {
        let status = terraphim_update::UpdateStatus::UpToDate("1.2.3".to_string());
        match classify_update_status(status) {
            UpdateCommandOutcome::Applied(terraphim_update::UpdateStatus::UpToDate(version)) => {
                assert_eq!(version, "1.2.3");
            }
            other => panic!("expected Applied(UpToDate), got {other:?}"),
        }
    }
}

// Reads the configuration directly and skips the thesaurus/rolegraph build that
// `TuiService::new` does (~63% of startup per profiling). See the comment at the
// call site for the broader rationale (Refs #120).
async fn handle_roles_list_command(config_path: Option<String>) -> Result<()> {
    let config = TuiService::load_config(config_path, false).await?;
    let selected = TuiService::selected_role_of(&config);
    for (name, shortname) in TuiService::roles_with_info_of(&config) {
        let marker = if name == selected.to_string() {
            "*"
        } else {
            " "
        };
        if let Some(short) = shortname {
            println!("{} {} ({})", marker, name, short);
        } else {
            println!("{} {}", marker, name);
        }
    }
    Ok(())
}

struct SetupArgs {
    template: Option<String>,
    path: Option<String>,
    add_role: bool,
    list_templates: bool,
}

async fn handle_setup_command(args: SetupArgs, service: &TuiService) -> Result<()> {
    use onboarding::{
        SetupMode, SetupResult, apply_template, list_templates as get_templates, run_setup_wizard,
    };

    // List templates and exit if requested
    if args.list_templates {
        println!("Available templates:\n");
        for template in get_templates() {
            let path_note = if template.requires_path {
                " (requires --path)"
            } else if template.default_path.is_some() {
                &format!(" (default: {})", template.default_path.as_ref().unwrap())
            } else {
                ""
            };
            println!("  {} - {}{}", template.id, template.description, path_note);
        }
        println!("\nUse --template <id> to apply a template directly.");
        return Ok(());
    }

    // Apply template directly if specified
    if let Some(template_id) = args.template {
        println!("Applying template: {}", template_id);
        match apply_template(&template_id, args.path.as_deref()) {
            Ok(role) => {
                // Save the role to config
                if args.add_role {
                    service.add_role(role.clone()).await?;
                    println!("Role '{}' added to configuration.", role.name);
                } else {
                    service.set_role(role.clone()).await?;
                    println!("Configuration set to role '{}'.", role.name);
                }
                return Ok(());
            }
            Err(e) => {
                eprintln!("Failed to apply template: {}", e);
                std::process::exit(1);
            }
        }
    }

    // Run interactive wizard
    let mode = if args.add_role {
        SetupMode::AddRole
    } else {
        SetupMode::FirstRun
    };

    match run_setup_wizard(mode).await {
        Ok(SetupResult::Template {
            template,
            custom_path: _,
            role,
        }) => {
            if args.add_role {
                service.add_role(role.clone()).await?;
                println!(
                    "\nRole '{}' added from template '{}'.",
                    role.name, template.id
                );
            } else {
                service.set_role(role.clone()).await?;
                println!(
                    "\nConfiguration set to role '{}' from template '{}'.",
                    role.name, template.id
                );
            }
        }
        Ok(SetupResult::Custom { role }) => {
            if args.add_role {
                service.add_role(role.clone()).await?;
                println!("\nCustom role '{}' added to configuration.", role.name);
            } else {
                service.set_role(role.clone()).await?;
                println!("\nConfiguration set to custom role '{}'.", role.name);
            }
        }
        Ok(SetupResult::Cancelled) => {
            println!("\nSetup cancelled.");
        }
        Err(onboarding::OnboardingError::NotATty) => {
            eprintln!(
                "Interactive mode requires a terminal. Use --template for non-interactive setup."
            );
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("Setup failed: {}", e);
            std::process::exit(1);
        }
    }

    Ok(())
}

// Fuzzy suggestion arm extracted from `run_offline_command`. The Suggest arm
// reads the query from stdin (when `--query` is not given), resolves the
// active role, asks the thesaurus for fuzzy matches above the configured
// threshold, and prints either a JSON payload or a human-readable listing.
//
// The body has no machine-readable / mode-specific branches and never inspects
// `output`, so `output: &CommandOutputConfig` is intentionally omitted from the
// signature. Like `handle_search_command`, the function takes `&Command` rather
// than a dedicated `*Args` struct and re-destructures the variant internally:
// variants are not types in Rust, so `&Command::Suggest` is not valid syntax.
// The caller (the early-return in `run_offline_command`) has already verified
// the variant via `if let Command::Suggest { .. }`, so the `else` branch is
// truly unreachable.
async fn handle_suggest_command(service: &TuiService, suggest: &Command) -> Result<()> {
    let Command::Suggest {
        query,
        role,
        fuzzy: _,
        threshold,
        limit,
        json,
    } = suggest
    else {
        unreachable!("handle_suggest_command called with non-Suggest command")
    };

    let input_query = match query {
        Some(q) => q.clone(),
        None => {
            use std::io::Read;
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            buffer.trim().to_string()
        }
    };

    let role_name = service.resolve_role(role.as_deref()).await?;

    let suggestions = service
        .fuzzy_suggest(&role_name, &input_query, *threshold, Some(*limit))
        .await?;

    if *json {
        println!("{}", serde_json::to_string(&suggestions)?);
    } else if suggestions.is_empty() {
        println!(
            "No suggestions found for '{}' with threshold {}",
            input_query, threshold
        );
    } else {
        println!(
            "Suggestions for '{}' (threshold: {}):",
            input_query, threshold
        );
        for s in &suggestions {
            println!("  {} (similarity: {:.2})", s.term, s.similarity);
        }
    }

    Ok(())
}

struct ReplaceArgs {
    text: Option<String>,
    role: Option<String>,
    format: Option<String>,
    boundary: BoundaryMode,
    json: bool,
    fail_open: bool,
}

// First post-TuiService match arm extracted. The Replace handler is
// ~150 LOC of inline thesaurus-driven text replacement; pulling it out
// makes the surrounding match block shorter and easier to review. The
// body shape (calls `service.get_thesaurus`, runs `ReplacementService`,
// emits JSON or plain output, returns `Ok`) is structurally similar to
// other post-TuiService arms (`Validate`, `Hook`) that follow.
async fn handle_replace_command(args: ReplaceArgs, service: &TuiService) -> Result<()> {
    let input_text = match args.text {
        Some(t) => t,
        None => {
            use std::io::Read;
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            buffer
        }
    };

    let role_name = service.resolve_role(args.role.as_deref()).await?;

    let link_type = match args.format.as_deref() {
        Some("markdown") => terraphim_hooks::LinkType::MarkdownLinks,
        Some("wiki") => terraphim_hooks::LinkType::WikiLinks,
        Some("html") => terraphim_hooks::LinkType::HTMLLinks,
        _ => terraphim_hooks::LinkType::PlainText,
    };

    let thesaurus = match service.get_thesaurus(&role_name).await {
        Ok(t) => t,
        Err(e) => {
            if args.fail_open {
                let hook_result =
                    terraphim_hooks::HookResult::fail_open(input_text.clone(), e.to_string());
                if args.json {
                    println!("{}", serde_json::to_string(&hook_result)?);
                } else {
                    eprintln!("Warning: {}", e);
                    print!("{}", input_text);
                }
                return Ok(());
            } else {
                return Err(e);
            }
        }
    };

    let replacement_service =
        terraphim_hooks::ReplacementService::new(thesaurus.clone()).with_link_type(link_type);

    let hook_result = match args.boundary {
        _ if let Some(term) = role_search::lookup(&thesaurus, &input_text) => {
            let result = input_text.replacen(
                input_text.trim(),
                &format_replacement_link(term, link_type),
                1,
            );
            terraphim_hooks::HookResult::success(input_text.clone(), result)
        }
        BoundaryMode::None => {
            // Standard replacement - match anywhere
            if args.fail_open {
                replacement_service.replace_fail_open(&input_text)
            } else {
                replacement_service.replace(&input_text)?
            }
        }
        BoundaryMode::Word => {
            // Word boundary mode - only match at word boundaries
            let matches_result = replacement_service.find_matches(&input_text);
            match matches_result {
                Ok(matches) => {
                    // Filter matches to only those at word boundaries
                    let filtered_matches: Vec<_> = matches
                        .into_iter()
                        .filter(|m| {
                            if let Some((start, end)) = m.pos {
                                is_at_word_boundary(&input_text, start, end)
                            } else {
                                false
                            }
                        })
                        .collect();

                    if filtered_matches.is_empty() {
                        terraphim_hooks::HookResult::pass_through(input_text.clone())
                    } else {
                        // Apply filtered matches in reverse order to preserve positions
                        let mut result = input_text.clone();
                        let mut sorted_matches = filtered_matches;
                        #[allow(clippy::unnecessary_sort_by)]
                        sorted_matches.sort_by(|a, b| b.pos.cmp(&a.pos));

                        for m in sorted_matches {
                            if let Some((start, end)) = m.pos {
                                let replacement =
                                    format_replacement_link(&m.normalized_term, link_type);
                                result.replace_range(start..end, &replacement);
                            }
                        }

                        terraphim_hooks::HookResult::success(input_text.clone(), result)
                    }
                }
                Err(e) => {
                    if args.fail_open {
                        terraphim_hooks::HookResult::fail_open(input_text.clone(), e.to_string())
                    } else {
                        return Err(anyhow::anyhow!("Failed to find matches: {}", e));
                    }
                }
            }
        }
    };

    if args.json {
        println!("{}", serde_json::to_string(&hook_result)?);
    } else {
        if let Some(ref err) = hook_result.error {
            eprintln!("Warning: {}", err);
        }
        print!("{}", hook_result.result);
    }

    Ok(())
}

// Largest single extraction from `run_offline_command`. The `Search` arm is the
// original entry point of `run_offline_command` and carries the full
// `Command::Search` variant destructuring (eleven fields) along with the
// machine-readable formatter path and the `fail-on-empty` exit-code path.
//
// Passing `&Command` rather than a dedicated `SearchArgs` struct keeps this
// diff focused on the extraction itself. The body destructures `search`
// internally via `let Command::Search { .. } = search else { unreachable!() }`,
// so the caller has already verified the variant. `output` is taken by
// reference because the body inspects `output.is_machine_readable()`,
// `output.mode`, and `output.robot`; passing it through here means the
// surrounding match block no longer needs to keep it in scope across arms.
async fn handle_search_command(
    service: &TuiService,
    output: &CommandOutputConfig,
    search: &Command,
) -> Result<()> {
    let Command::Search {
        query,
        terms,
        operator,
        role,
        limit,
        fail_on_empty,
        include_pinned,
        min_quality,
        max_tokens,
        max_content_length,
        fields,
        folder: _,
    } = search
    else {
        unreachable!("handle_search_command called with non-Search command")
    };

    let (role_name, auto) = service
        .resolve_or_auto_route(role.as_deref(), query)
        .await?;
    if let Some(ref ar) = auto {
        eprintln!("{}", format_auto_route_line(ar));
    }

    let dictionary = service.get_thesaurus(&role_name).await;
    let exact = dictionary
        .as_ref()
        .ok()
        .and_then(|dict| role_search::lookup(dict, query));
    let results = if let Some(additional_terms) = terms {
        // Multi-term query with logical operators
        let mut all_terms = vec![query.as_str().to_string()];
        all_terms.extend(additional_terms.iter().cloned());

        let op_str = match operator {
            Some(LogicalOperatorCli::And) => "AND",
            Some(LogicalOperatorCli::Or) | None => "OR", // Default to OR
        };
        if !output.is_machine_readable() {
            println!(
                "Multi-term search: {} terms using {} operator",
                all_terms.len(),
                op_str
            );
        }

        let search_query = SearchQuery {
            search_term: NormalizedTermValue::from(all_terms[0].as_str()),
            search_terms: if all_terms.len() > 1 {
                Some(
                    all_terms[1..]
                        .iter()
                        .map(|t| NormalizedTermValue::from(t.as_str()))
                        .collect(),
                )
            } else {
                None
            },
            operator: operator.as_ref().map(|op| op.clone().into()),
            skip: Some(0),
            limit: Some(*limit),
            include_pinned: *include_pinned,
            role: Some(role_name.clone()),
            layer: Layer::default(),
            min_quality: *min_quality,
        };

        service.search_with_query(&search_query).await?
    } else {
        // Score the canonical phrase in its own right. A multi-term OR
        // changes graph scores and can hide the direct hit behind the limit.
        let budget = if output.is_machine_readable() {
            max_content_length.unwrap_or(if output.robot { 2000 } else { usize::MAX })
        } else {
            120
        };
        let original = NormalizedTermValue::from(query.as_str());
        // A role can also return unscored literal hits. Break those ties
        // before limiting, while preserving backend limits for patterns.
        let plain_role_query = dictionary.as_ref().is_ok_and(|dict| !dict.is_empty())
            && !original.as_str().is_empty()
            && regex::escape(original.as_str()) == original.as_str();
        let mut search_query = SearchQuery {
            search_term: exact.map_or_else(|| original.clone(), |term| term.value.clone()),
            search_terms: None,
            operator: None,
            skip: Some(0),
            // Any matching record could carry the newest revision. Only
            // oversample ordinary free text to a bounded candidate window.
            limit: if exact.is_some()
                || (plain_role_query && role_search::is_identifier(original.as_str()))
            {
                None
            } else if plain_role_query {
                Some((*limit).max(32))
            } else {
                Some(*limit)
            },
            include_pinned: *include_pinned,
            role: Some(role_name.clone()),
            layer: Layer::default(),
            min_quality: *min_quality,
        };
        let mut docs = service.search_with_query(&search_query).await?;
        if let Some(term) = exact {
            if term.value != original {
                search_query.search_term = original.clone();
                docs.extend(service.search_with_query(&search_query).await?);
            }
            let label = role_search::additional_label(term);
            if let Some(phrase) = &label
                && phrase != &original
            {
                search_query.search_term = phrase.clone();
                docs.extend(service.search_with_query(&search_query).await?);
            }
            role_search::rank(
                docs,
                term.value.as_str(),
                label.as_ref(),
                original.as_str(),
                *include_pinned,
                *limit,
                budget,
            )?
        } else if plain_role_query {
            role_search::focus_literal(&mut docs, original.as_str(), budget);
            docs.into_iter().take(*limit).collect()
        } else {
            docs
        }
    };

    let results_count = results.len();
    if output.is_machine_readable() {
        use robot::schema::{SearchResultItem, SearchResultsData};
        use robot::{ResponseMeta, RobotConfig, RobotFormatter, RobotResponse};
        use std::time::Instant;

        let start = Instant::now();
        let robot_format = match output.mode {
            CommandOutputMode::JsonCompact => robot::output::OutputFormat::Minimal,
            _ => robot::output::OutputFormat::Json,
        };
        let mut robot_config = RobotConfig::new()
            .with_format(robot_format)
            .with_max_results(*limit);
        if let Some(mt) = max_tokens {
            robot_config = robot_config.with_max_tokens(*mt);
        } else if output.robot {
            robot_config = robot_config.with_max_tokens(8000);
        }
        if let Some(mcl) = max_content_length {
            robot_config = robot_config.with_max_content_length(*mcl);
        } else if output.robot {
            robot_config = robot_config.with_max_content_length(2000);
        }
        if let Some(fm) = fields {
            robot_config = robot_config.with_fields(fm.clone());
        }

        let formatter = RobotFormatter::new(robot_config.clone());
        let max_results = robot_config.max_results.unwrap_or(*limit);
        let truncated_results: Vec<_> = results.into_iter().take(max_results).collect();
        let total = truncated_results.len();

        let items: Vec<SearchResultItem> = truncated_results
            .iter()
            .enumerate()
            .map(|(i, doc)| {
                let preview = doc.description.as_deref().or(if doc.body.is_empty() {
                    None
                } else {
                    Some(doc.body.as_str())
                });
                let (preview_text, preview_truncated) = match preview {
                    Some(text) => {
                        let (t, was_truncated) = formatter.truncate_content(text.trim());
                        (Some(t), was_truncated)
                    }
                    None => (None, false),
                };
                SearchResultItem {
                    rank: i + 1,
                    id: doc.id.clone(),
                    title: doc.title.clone(),
                    url: if doc.url.is_empty() {
                        None
                    } else {
                        Some(doc.url.clone())
                    },
                    score: doc.rank.unwrap_or_default() as f64,
                    preview: preview_text,
                    source: None,
                    date: None,
                    preview_truncated,
                }
            })
            .collect();

        let (concepts_matched, thesaurus_matched) = match dictionary.as_ref() {
            Ok(_) if let Some(term) = exact => (
                vec![term.value.to_string()],
                vec![query.trim().to_lowercase()],
            ),
            Ok(thesaurus) => {
                let concepts = terraphim_automata::compute_concepts_matched(query, thesaurus);
                // `thesaurus_matched` used to be a naive substring scan, so any
                // term appearing *inside* a longer query word was reported --
                // the two-letter term `ce` matched `con(ce)pt`. Derive it from
                // the same boundary-aware matcher that produces `concepts`, so
                // the two fields can never disagree.
                let matched: std::collections::HashSet<String> =
                    concepts.iter().map(|c| c.to_lowercase()).collect();
                let thesaurus_terms: Vec<String> = thesaurus
                    .keys()
                    .filter(|key| matched.contains(&key.to_string().to_lowercase()))
                    .map(|key| key.to_string())
                    .collect();
                (concepts, thesaurus_terms)
            }
            Err(e) => {
                log::debug!(
                    "get_thesaurus failed for {}: {}; concepts_matched empty",
                    role_name,
                    e
                );
                (Vec::new(), Vec::new())
            }
        };

        let wildcard_fallback = concepts_matched.is_empty();
        let data = SearchResultsData {
            results: items,
            total_matches: total,
            concepts_matched,
            thesaurus_matched,
            wildcard_fallback,
        };

        let meta = ResponseMeta::new("search")
            .with_elapsed(start.elapsed().as_millis() as u64)
            .with_query(query)
            .with_role(role_name.as_str());
        let response = RobotResponse::success(data, meta);
        let output_str = formatter.format(&response)?;
        println!("{}", output_str);
    } else {
        for doc in results.iter() {
            let snippet = doc
                .description
                .as_deref()
                .or(if doc.body.is_empty() {
                    None
                } else {
                    Some(doc.body.as_str())
                })
                .map(|s| truncate_snippet(s.trim(), 120));
            println!("[{}] {}", doc.rank.unwrap_or_default(), doc.title);
            if !doc.url.is_empty() {
                println!("    {}", doc.url);
            }
            if let Some(snip) = snippet {
                println!("    {}", snip);
            }
            println!();
        }
    }
    if *fail_on_empty && results_count == 0 {
        std::process::exit(robot::exit_codes::ExitCode::ErrorNotFound.code().into());
    }
    Ok(())
}

async fn run_offline_command(
    command: Command,
    output: CommandOutputConfig,
    config_path: Option<String>,
) -> Result<()> {
    // Handle stateless commands that don't need TuiService first
    if let Command::Guard {
        skill,
        command: guard_command,
        json,
        fail_open,
        guard_thesaurus,
        guard_allowlist,
        explain,
    } = &command
    {
        if let Some(path) = skill {
            return guard_patterns::check_skill(path, *json);
        }
        return handle_guard_command(&GuardArgs {
            command: guard_command,
            json: *json,
            fail_open: *fail_open,
            guard_thesaurus,
            guard_allowlist,
            explain: *explain,
        })
        .await;
    }

    // CheckUpdate is stateless - handle before TuiService initialization
    if let Command::CheckUpdate = &command {
        return handle_check_update_command().await;
    }

    // Update is stateless - handle before TuiService initialization
    if let Command::Update = &command {
        return handle_update_command().await;
    }

    // Config validate is stateless - handle before TuiService initialization
    if let Command::Config {
        sub: ConfigSub::Validate,
    } = &command
    {
        return run_config_validate().await;
    }

    // `config show` and the read-only `roles` subcommands need the configuration but not
    // the thesaurus or rolegraph that `ConfigState::new` builds. Profiling put that build at
    // ~63% of startup -- a full markdown AST parse per knowledge-graph file, done twice --
    // so they load the config directly and skip it. The integration suite drives exactly
    // these commands 20-30 times per test. Refs #120.
    if let Command::Config {
        sub: ConfigSub::Show,
    } = &command
    {
        let config = TuiService::load_config(config_path, false).await?;
        println!("{}", serde_json::to_string_pretty(&config)?);
        return Ok(());
    }

    if let Command::Roles {
        sub: RolesSub::List,
    } = &command
    {
        return handle_roles_list_command(config_path).await;
    }

    // Cache is stateless - handle before TuiService initialization
    if let Command::Cache { sub } = &command {
        return run_cache_command(sub, config_path).await;
    }

    // Learn is stateless - handle before TuiService initialization.
    // Must be last early-return because it consumes `command` via destructuring.
    if let Command::Learn { sub } = command {
        return learn_command::run_learn_command(sub).await;
    }

    // Memory lifecycle CLI commands are handled before TuiService initialization:
    // most of them only touch the evolution store. `retrieve` is the exception --
    // it needs the role's thesaurus -- so `config_path` is threaded through and it
    // builds its own service, rather than every memory command paying for one.
    if let Command::Memory { sub } = command {
        return memory_command::run_memory_command(sub, &output, config_path).await;
    }

    let personal = config_path.is_none();
    let service = TuiService::new(config_path, false).await?;

    // Suggest is a stateful command (needs the thesaurus / role index the
    // `TuiService` exposes via `fuzzy_suggest`), so it lives in the same
    // early-return tier as `Search`. Pulling it out ahead of the match keeps
    // `run_offline_command` from growing another long body and lets the body
    // take `&Command` (re-destructured internally) just like Search does.
    if let Command::Suggest { .. } = &command {
        return handle_suggest_command(&service, &command).await;
    }

    // Search is the largest single arm. Pulling it out ahead of the match
    // block mirrors how Guard / CheckUpdate / Update / Cache / Learn / Memory
    // are already handled -- they short-circuit before the match consumes
    // `command` so they can pass `&command` (or move sub-fields out of it)
    // to the dedicated handler. The remaining arms all need to consume
    // `command` directly, so the match stays below.
    if let Command::Search { .. } = &command {
        return handle_search_command(&service, &output, &command).await;
    }

    match command {
        Command::Roles { sub } => handle_roles_command(sub, &service, personal).await,
        Command::LinkedTask(_) | Command::Librarian(_) => {
            unreachable!("handled before service startup")
        }
        Command::Config { sub } => handle_config_command(sub, &service, personal).await,
        Command::Graph {
            role,
            top_k,
            pinned,
        } => {
            handle_graph_command(
                GraphArgs {
                    role,
                    top_k,
                    pinned,
                },
                &service,
            )
            .await
        }
        Command::Kg { sub } => handle_kg_command(sub, &service).await,
        #[cfg(feature = "llm")]
        Command::Chat {
            role,
            prompt,
            model,
        } => {
            handle_chat_command(
                ChatArgs {
                    role,
                    prompt,
                    model,
                },
                &service,
            )
            .await
        }
        Command::Extract {
            text,
            role,
            exclude_term,
        } => {
            handle_extract_command(
                ExtractArgs {
                    text,
                    role,
                    exclude_term,
                },
                &service,
            )
            .await
        }
        Command::Replace {
            text,
            role,
            format,
            boundary,
            json,
            fail_open,
        } => {
            return handle_replace_command(
                ReplaceArgs {
                    text,
                    role,
                    format,
                    boundary,
                    json,
                    fail_open,
                },
                &service,
            )
            .await;
        }
        Command::Validate {
            text,
            role,
            connectivity,
            domain_model,
            checklist,
            json,
        } => {
            return handle_validate_command(
                ValidateArgs {
                    text,
                    role,
                    connectivity,
                    domain_model,
                    checklist,
                    json,
                },
                &service,
            )
            .await;
        }
        Command::Suggest { .. } => {
            unreachable!("Suggest commands are handled after TuiService initialization")
        }
        Command::Hook {
            hook_type,
            input,
            role,
            json: _,
            with_guard,
            no_with_guard,
            rewrite,
            guard_program,
        } => {
            return handle_hook_command(
                HookArgs {
                    hook_type,
                    input,
                    role,
                    with_guard,
                    no_with_guard,
                    rewrite,
                    guard_program,
                },
                &service,
            )
            .await;
        }
        Command::Guard { .. } => {
            // Handled above before TuiService initialization
            unreachable!("Guard command should be handled before TuiService initialization")
        }
        Command::Setup {
            template,
            path,
            add_role,
            list_templates,
        } => {
            return handle_setup_command(
                SetupArgs {
                    template,
                    path,
                    add_role,
                    list_templates,
                },
                &service,
            )
            .await;
        }
        Command::CheckUpdate => {
            unreachable!("CheckUpdate command should be handled before TuiService initialization")
        }
        Command::Update => {
            unreachable!("Update command should be handled before TuiService initialization")
        }
        Command::Agenda { .. } => unreachable!("agenda runs before service startup"),
        Command::Learn { .. } => {
            unreachable!("Learn command should be handled before TuiService initialization")
        }
        Command::Memory { .. } => {
            unreachable!("Memory command should be handled before TuiService initialization")
        }

        #[cfg(feature = "repl-sessions")]
        Command::Sessions {
            sub,
            refresh,
            no_cache,
        } => handle_sessions_command(sub, refresh, no_cache, &output).await,
        #[cfg(feature = "repl-sessions")]
        Command::Thread { .. } => unreachable!("thread runs before service startup"),

        Command::Listen {
            identity, config, ..
        } => {
            if let Some(id) = identity {
                println!("listener would start with identity: {}", id);
            }
            if let Some(path) = config.as_deref() {
                println!("listener config: {}", path);
            }
            Ok(())
        }
        Command::Interactive => {
            unreachable!("Interactive mode should be handled above")
        }

        #[cfg(feature = "repl")]
        Command::Repl { .. } => {
            unreachable!("REPL mode should be handled above")
        }
        Command::Decisions { .. } => unreachable!("decisions handled before initialisation"),
        Command::Robot { .. } => {
            unreachable!("Robot commands are handled in main()")
        }
        Command::Cache { .. } => {
            unreachable!("Cache commands are handled before TuiService initialization")
        }
        Command::Search { .. } => {
            unreachable!("Search commands are handled after TuiService initialization")
        }
    }
}

// Post-TuiService arm extracted (step 5.6). The Sessions arm is the largest
// remaining inline branch (~220 LOC): it shadows the outer TuiService with
// its own terraphim_sessions::SessionService, loads the on-disk session
// cache, then fans out over Sources/List/Search/Stats/Expand with
// machine-readable and human-readable renderings of each.
//
// The handler takes `sub: SessionsSub` by value (the match consumes
// `command`) and `output: &CommandOutputConfig` because every sub-arm
// branches on `output.is_machine_readable()` / `output.mode`. It does NOT
// take `&TuiService`: session state lives in SessionService, and the arm
// never touches the thesaurus or role index.
async fn handle_sessions_command(
    sub: SessionsSub,
    refresh: bool,
    no_cache: bool,
    output: &CommandOutputConfig,
) -> Result<()> {
    use session_output::*;
    use terraphim_sessions::SessionService;

    let service = SessionService::new();

    if !matches!(&sub, SessionsSub::Sources) {
        service
            .load_or_import_persistent(
                &get_session_cache_path(),
                terraphim_sessions::SessionCachePolicy { refresh, no_cache },
            )
            .await?;
    }

    match sub {
        SessionsSub::Sources => {
            let sources = service.detect_sources();
            if output.is_machine_readable() {
                let payload = SourcesOutput {
                    count: sources.len(),
                    sources: sources
                        .into_iter()
                        .map(|s| {
                            let available = s.is_available();
                            SourceEntry {
                                id: s.id,
                                name: s.name,
                                available,
                            }
                        })
                        .collect(),
                };
                print_json_output(&payload, output.mode)?;
            } else if sources.is_empty() {
                println!("No session sources detected.");
            } else {
                println!("Available session sources:");
                for source in sources {
                    let status = if source.is_available() {
                        "available"
                    } else {
                        "not found"
                    };
                    println!(
                        "  - {} ({})",
                        source.name.unwrap_or_else(|| source.id.clone()),
                        status
                    );
                }
            }
            Ok(())
        }
        SessionsSub::List { limit } => {
            let sessions = service.list_sessions().await;
            if output.is_machine_readable() {
                let session_entries: Vec<SessionEntry> = sessions
                    .iter()
                    .take(limit)
                    .map(|s| SessionEntry {
                        id: s.id.to_string(),
                        title: s.title.clone(),
                        message_count: s.message_count(),
                        source: s.source.clone(),
                    })
                    .collect();
                let shown = session_entries.len();
                let payload = SessionListOutput {
                    total: sessions.len(),
                    shown,
                    sessions: session_entries,
                };
                print_json_output(&payload, output.mode)?;
            } else if sessions.is_empty() {
                println!("No sessions found.");
            } else {
                println!("Cached sessions ({} total):", sessions.len());
                for session in sessions.iter().take(limit) {
                    println!("{}", human_session_list_line(session));
                }
                if sessions.len() > limit {
                    println!("  ... and {} more", sessions.len() - limit);
                }
            }
            Ok(())
        }
        SessionsSub::Search { query, limit } => {
            let results = service.search(&query).await;
            if output.is_machine_readable() {
                let entries: Vec<SessionSearchEntry> = results
                    .iter()
                    .take(limit)
                    .map(|s| {
                        let preview = s
                            .messages
                            .iter()
                            .find(|msg| msg.content.to_lowercase().contains(&query.to_lowercase()))
                            .map(|msg| {
                                let p: String = msg.content.chars().take(100).collect();
                                p
                            });
                        SessionSearchEntry {
                            id: s.id.to_string(),
                            title: s.title.clone(),
                            message_count: s.message_count(),
                            preview,
                        }
                    })
                    .collect();
                let shown = entries.len();
                let payload = SessionSearchOutput {
                    query: query.clone(),
                    total: results.len(),
                    shown,
                    sessions: entries,
                };
                print_json_output(&payload, output.mode)?;
                if results.is_empty() {
                    std::process::exit(robot::exit_codes::ExitCode::ErrorNotFound.code().into());
                }
            } else if results.is_empty() {
                println!("No sessions matching '{}'.", query);
            } else {
                println!("Found {} matching sessions:", results.len());
                for session in results.iter().take(limit) {
                    println!("{}", human_session_search_line(session));
                    for msg in &session.messages {
                        let content_lower = msg.content.to_lowercase();
                        if content_lower.contains(&query.to_lowercase()) {
                            let preview: String = msg.content.chars().take(100).collect();
                            println!("    > {}", preview);
                            break;
                        }
                    }
                }
            }
            Ok(())
        }
        SessionsSub::Stats => {
            let stats = service.statistics().await;
            if output.is_machine_readable() {
                let payload = SessionStatsOutput {
                    total_sessions: stats.total_sessions,
                    total_messages: stats.total_messages,
                    total_user_messages: stats.total_user_messages,
                    total_assistant_messages: stats.total_assistant_messages,
                    by_source: stats.sessions_by_source,
                };
                print_json_output(&payload, output.mode)?;
            } else {
                println!("Session Statistics:");
                println!("  Total sessions: {}", stats.total_sessions);
                println!("  Total messages: {}", stats.total_messages);
                println!("  User messages: {}", stats.total_user_messages);
                println!("  Assistant messages: {}", stats.total_assistant_messages);
                if !stats.sessions_by_source.is_empty() {
                    println!("  By source:");
                    for (source, count) in stats.sessions_by_source {
                        println!("    - {}: {}", source, count);
                    }
                }
            }
            Ok(())
        }
        SessionsSub::Expand {
            id,
            context_lines: _,
        } => {
            let session = service.get_session(&id).await;
            match session {
                None => {
                    if !output.is_machine_readable() {
                        eprintln!("Session '{}' not found.", id);
                    }
                    std::process::exit(robot::exit_codes::ExitCode::ErrorNotFound.code().into());
                }
                Some(session) => {
                    if output.is_machine_readable() {
                        let payload = SessionExpandOutput {
                            id: session.id.clone(),
                            title: session.title.clone(),
                            message_count: session.message_count(),
                            messages: session
                                .messages
                                .iter()
                                .map(|msg| ExpandedMessage {
                                    idx: msg.idx,
                                    role: msg.role.to_string(),
                                    content: msg.content.clone(),
                                })
                                .collect(),
                        };
                        print_json_output(&payload, output.mode)?;
                    } else {
                        let title = session.title.as_deref().unwrap_or("(untitled)");
                        println!("Session: {} ({})", title, session.id);
                        println!("Messages: {}", session.message_count());
                        println!("{}", "=".repeat(80));
                        for msg in &session.messages {
                            println!("[{}]", msg.role);
                            println!("{}", msg.content);
                            println!("{}", "-".repeat(40));
                        }
                    }
                    Ok(())
                }
            }
        }
    }
}

// Post-TuiService arm extracted (step 5.7). The Config arm fans out over
// Show / Set / Validate / Reload. Validate is unreachable here (handled as
// a stateless early-return before TuiService init); Reload re-reads
// DeviceSettings and reloads roles from the configured JSON.
//
// The handler takes `sub: ConfigSub` by value (the match consumes
// `command`) and `service: &TuiService` for get_config /
// update_selected_role / save_config / reload_from_json. `output` is not
// needed: every sub-arm prints directly and none inspects the output mode.
async fn handle_config_command(sub: ConfigSub, service: &TuiService, personal: bool) -> Result<()> {
    match sub {
        ConfigSub::Show => {
            let config = service.get_config().await;
            println!("{}", serde_json::to_string_pretty(&config)?);
        }
        ConfigSub::Set { key, value } => match key.as_str() {
            "selected_role" => {
                let role_name = RoleName::new(&value);
                service.persist_cli_selection(role_name, personal).await?;
                println!("updated selected_role to {}", value);
            }
            _ => {
                println!("unsupported key: {}", key);
            }
        },
        ConfigSub::Validate => {
            // Handled as early-return above; should not reach here
            unreachable!("config validate is handled before TuiService init");
        }
        ConfigSub::Reload => {
            let ds = terraphim_settings::DeviceSettings::load_from_env_and_file(None)
                .unwrap_or_else(|_| terraphim_settings::DeviceSettings::default_embedded());
            match &ds.role_config {
                Some(path) => match service.reload_from_json(path).await {
                    Ok(count) => {
                        println!(
                            "Reloaded {} role(s) from '{}' and saved to persistence",
                            count, path
                        );
                    }
                    Err(e) => {
                        eprintln!("Failed to reload from '{}': {:?}", path, e);
                        std::process::exit(1);
                    }
                },
                None => {
                    eprintln!("No role_config set in settings.toml. Nothing to reload.");
                    eprintln!("Add role_config = \"path/to/roles.json\" to your settings.toml");
                    std::process::exit(1);
                }
            }
        }
    }
    Ok(())
}

// Post-TuiService arm extracted (step 5.8). The Roles arm fans out over
// List / Select. List is unreachable here: it is caught by the
// pre-TuiService early return (handle_roles_list_command, Refs #120) so it
// never initialises the service. Select resolves a role by name or
// shortname, persists it, and prints the selection.
//
// The handler takes `sub: RolesSub` by value (the match consumes
// `command`) and `service: &TuiService`. The output config is not needed:
// both sub-arms print directly and neither inspects the output mode.
async fn handle_roles_command(sub: RolesSub, service: &TuiService, personal: bool) -> Result<()> {
    match sub {
        // Handled as a stateless early-return before TuiService init
        // (handle_roles_list_command, Refs #120); should not reach here.
        RolesSub::List => {
            unreachable!("roles list is handled before TuiService init")
        }
        RolesSub::Select { name } => {
            // Find role by name or shortname
            let role_name = service
                .find_role_by_name_or_shortname(&name)
                .await
                .ok_or_else(|| {
                    anyhow::anyhow!("Role '{}' not found (checked name and shortname)", name)
                })?;
            service
                .persist_cli_selection(role_name.clone(), personal)
                .await?;
            println!("selected:{}", role_name);
        }
    }
    Ok(())
}

// Post-TuiService arm extracted (step 5.9). Graph prints a role's knowledge
// graph -- pinned entries only, or the top-k by rank.
struct GraphArgs {
    role: Option<String>,
    top_k: usize,
    pinned: bool,
}

async fn handle_graph_command(args: GraphArgs, service: &TuiService) -> Result<()> {
    let GraphArgs {
        role,
        top_k,
        pinned,
    } = args;
    let role_name = service.resolve_role(role.as_deref()).await?;

    if pinned {
        let pinned_concepts = service.get_role_graph_pinned(&role_name).await?;
        for concept in pinned_concepts {
            println!("{}", concept);
        }
    } else {
        let concepts = service.get_role_graph_top_k(&role_name, top_k).await?;
        for concept in concepts {
            println!("{}", concept);
        }
    }
    Ok(())
}

// Post-TuiService arm extracted (step 5.9). Kg manages knowledge graph
// entries; currently only the List subcommand exists, printing the same
// pinned / top-k listing as Graph.
async fn handle_kg_command(sub: KgSub, service: &TuiService) -> Result<()> {
    match sub {
        KgSub::List {
            role,
            top_k,
            pinned,
        } => {
            let role_name = service.resolve_role(role.as_deref()).await?;

            if pinned {
                let pinned_concepts = service.get_role_graph_pinned(&role_name).await?;
                for concept in pinned_concepts {
                    println!("{}", concept);
                }
            } else {
                let concepts = service.get_role_graph_top_k(&role_name, top_k).await?;
                for concept in concepts {
                    println!("{}", concept);
                }
            }
            Ok(())
        }
    }
}

// Post-TuiService arm extracted (step 5.9). Chat sends a single prompt to
// the role's configured model and prints the response. Only compiled with
// the `llm` feature; the match arm keeps the same cfg gate.
#[cfg(feature = "llm")]
struct ChatArgs {
    role: Option<String>,
    prompt: String,
    model: Option<String>,
}

#[cfg(feature = "llm")]
async fn handle_chat_command(args: ChatArgs, service: &TuiService) -> Result<()> {
    let ChatArgs {
        role,
        prompt,
        model,
    } = args;
    let role_name = service.resolve_role(role.as_deref()).await?;

    let response = service.chat(&role_name, &prompt, model).await?;
    println!("{}", response);
    Ok(())
}

// Post-TuiService arm extracted (step 5.9). Extract finds paragraphs in the
// input text whose terms appear in the role's knowledge graph and prints
// each match with its matched term.
struct ExtractArgs {
    text: String,
    role: Option<String>,
    exclude_term: bool,
}

async fn handle_extract_command(args: ExtractArgs, service: &TuiService) -> Result<()> {
    let ExtractArgs {
        text,
        role,
        exclude_term,
    } = args;
    let role_name = service.resolve_role(role.as_deref()).await?;

    let results = service
        .extract_paragraphs(&role_name, &text, exclude_term)
        .await?;

    if results.is_empty() {
        println!("No matches found in the text.");
    } else {
        println!("Found {} paragraph(s):", results.len());
        for (i, (matched_term, paragraph)) in results.iter().enumerate() {
            println!("\n--- Match {} (term: '{}') ---", i + 1, matched_term);
            println!("{}", paragraph);
        }
    }

    Ok(())
}

struct ValidateArgs {
    text: Option<String>,
    role: Option<String>,
    connectivity: bool,
    domain_model: Option<std::path::PathBuf>,
    checklist: Option<String>,
    json: bool,
}

// Second post-TuiService match arm extracted. Validate follows the
// same template as Replace (step 5.1). The body shape is similar:
// calls service.validate(), formats output, returns Ok.
async fn handle_validate_command(args: ValidateArgs, service: &TuiService) -> Result<()> {
    let input_text = match args.text {
        Some(t) => t,
        None => {
            use std::io::Read;
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            buffer.trim().to_string()
        }
    };

    if let Some(path) = args.domain_model {
        let outcome = async {
            let role = service.resolve_role(args.role.as_deref()).await?;
            service.domain_connectivity(&role, &path, &input_text).await
        }
        .await;
        let result = outcome.unwrap_or_else(|error| {
            eprintln!("Domain validation failed: {error:#}");
            std::process::exit(2);
        });
        if args.json {
            println!("{}", serde_json::to_string(&result)?);
        } else {
            println!("{}", result.message);
            println!("Matched terms: {:?}", result.matched_terms);
        }
        return Ok(());
    }

    let role_name = service.resolve_role(args.role.as_deref()).await?;

    if args.connectivity {
        let result = service.check_connectivity(&role_name, &input_text).await?;

        if args.json {
            println!("{}", serde_json::to_string(&result)?);
        } else {
            println!("Connectivity Check for role '{}':", role_name);
            println!("  Connected: {}", result.connected);
            println!("  Matched terms: {:?}", result.matched_terms);
            println!("  {}", result.message);
        }
    } else if let Some(checklist_name) = args.checklist {
        // Reject an unknown name before doing any work. validate_checklist returns an
        // error for it, but the generic error path exits 0, so a typo'd checklist name
        // read as success to every shell gate. Exit 2 (usage error, as the other CLI
        // usage failures do) so it is distinguishable from "the checklist ran and the
        // text failed it", which is a successful run reporting passed: false.
        let available = checklist_names();
        if !available.iter().any(|n| n == &checklist_name) {
            eprintln!(
                "Error: Unknown checklist '{}'. Available: {:?}",
                checklist_name, available
            );
            std::process::exit(2);
        }
        let result = service
            .validate_checklist(&role_name, &checklist_name, &input_text)
            .await?;

        if args.json {
            println!("{}", serde_json::to_string(&result)?);
        } else {
            println!(
                "Checklist '{}' Validation for role '{}':",
                checklist_name, role_name
            );
            println!("  Passed: {}", result.passed);
            println!("  Score: {}/{}", result.satisfied.len(), result.total_items);
            if !result.satisfied.is_empty() {
                println!("  Satisfied items:");
                for item in &result.satisfied {
                    match result.evidence.get(item) {
                        Some(why) => println!("    ✓ {} ({})", item, why),
                        None => println!("    ✓ {}", item),
                    }
                }
            }
            if !result.missing.is_empty() {
                println!("  Missing items:");
                for item in &result.missing {
                    if result.unreachable.contains(item) {
                        println!(
                            "    ✗ {} (no knowledge-graph concept can credit this)",
                            item
                        );
                    } else {
                        println!("    ✗ {}", item);
                    }
                }
            }
        }
    } else {
        // Default validation: find matches
        let matches = service.find_matches(&role_name, &input_text).await?;

        if args.json {
            let output = serde_json::json!({
                "role": role_name.to_string(),
                "matched_count": matches.len(),
                "matches": matches.iter().map(|m| m.term.clone()).collect::<Vec<_>>()
            });
            println!("{}", serde_json::to_string(&output)?);
        } else {
            println!("Validation for role '{}':", role_name);
            println!("  Found {} matched term(s)", matches.len());
            for m in &matches {
                println!("    - {}", m.term);
            }
        }
    }

    Ok(())
}

struct HookArgs {
    hook_type: HookType,
    input: Option<String>,
    role: Option<String>,
    with_guard: bool,
    no_with_guard: bool,
    rewrite: bool,
    guard_program: Option<std::path::PathBuf>,
}

// Third post-TuiService match arm extracted. Hook follows the same
// template as Replace (5.1) and Validate (5.2). The body shape is
// similar: calls service.hook(...), formats output, returns Ok.
async fn handle_hook_command(args: HookArgs, service: &TuiService) -> Result<()> {
    // For pre-tool-use, default the guard check to ON so destructive
    // commands are denied unless the user explicitly opts out. Other
    // hook types (post-tool-use, pre-commit, prepare-commit-msg) fire
    // after execution or on text inputs and do not need a guard, so
    // they keep the user's explicit `--with-guard` setting. An
    // explicit `--no-with-guard` overrides everything.
    let with_guard =
        !args.no_with_guard && (args.with_guard || matches!(args.hook_type, HookType::PreToolUse));
    // Read JSON input from argument or stdin
    let input_json = match args.input {
        Some(i) => i,
        None => {
            use std::io::Read;
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            buffer
        }
    };

    let role_name = service.resolve_role(args.role.as_deref()).await?;

    // Parse input JSON
    let input_value: serde_json::Value = serde_json::from_str(&input_json)
        .map_err(|e| anyhow::anyhow!("Invalid JSON input: {}", e))?;

    match args.hook_type {
        HookType::PreToolUse => {
            // Extract tool_name and tool_input from the hook input
            let tool_name = input_value
                .get("tool_name")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            // Only process Bash commands
            if tool_name == "Bash" {
                if let Some(command) = input_value
                    .get("tool_input")
                    .and_then(|v| v.get("command"))
                    .and_then(|v| v.as_str())
                {
                    // Guard check if --with-guard flag is set (default ON
                    // for pre-tool-use; see the Hook args doc comment).
                    //
                    // The guard runs out of process: a crash, an abort or an
                    // OOM kill inside it must not turn into an allow, and the
                    // hook has to be able to say "the guard did not decide"
                    // instead of dying with it. When the guard produces no
                    // decision, the call is blocked. Refs #465.
                    if with_guard {
                        let guard_program = match args.guard_program.as_ref() {
                            Some(program) => program.clone(),
                            None => std::env::current_exe().map_err(|error| {
                                anyhow::anyhow!(
                                    "The guard could not be located, so the command cannot be \
                                     checked; blocking by default: {error}"
                                )
                            })?,
                        };

                        let outcome =
                            terraphim_agent::hook_guard::run_guard(&guard_program, command).await;

                        match outcome {
                            terraphim_agent::hook_guard::GuardOutcome::Block { reason } => {
                                // Output deny response for Claude Code
                                let output = serde_json::json!({
                                    "hookSpecificOutput": {
                                        "hookEventName": "PreToolUse",
                                        "permissionDecision": "deny",
                                        "permissionDecisionReason": format!(
                                            "BLOCKED: {}",
                                            reason
                                        )
                                    }
                                });
                                println!("{}", serde_json::to_string(&output)?);
                                return Ok(());
                            }
                            terraphim_agent::hook_guard::GuardOutcome::Failed { message } => {
                                // The guard did not decide, so the call is
                                // blocked: failing open would turn every
                                // internal failure of the guard into a bypass
                                // of the guard itself.
                                let output = serde_json::json!({
                                    "hookSpecificOutput": {
                                        "hookEventName": "PreToolUse",
                                        "permissionDecision": "deny",
                                        "permissionDecisionReason": format!(
                                            "BLOCKED: guard failed to produce a decision \
                                             ({message}); blocking by default"
                                        )
                                    }
                                });
                                println!("{}", serde_json::to_string(&output)?);
                                return Ok(());
                            }
                            terraphim_agent::hook_guard::GuardOutcome::Allow
                            | terraphim_agent::hook_guard::GuardOutcome::Sandbox { .. } => {}
                        }
                    }

                    // Substitution is opt-in. We always probe the
                    // replacement so we can warn the user when their
                    // command contained KG-replaceable substrings, but
                    // we only emit a rewritten command when `--rewrite`
                    // is set. This prevents the previous behaviour
                    // where any substring match could silently mutate
                    // a destructive command (Refs #126).
                    let thesaurus = service.get_thesaurus(&role_name).await?;
                    // Findings and replacement must use the same selected-role
                    // snapshot. Validating before moving the snapshot into the
                    // replacement service also avoids falling back to an
                    // unrelated process-global KG.
                    let kg_validation =
                        kg_validation::validate_command_with_thesaurus(command, &thesaurus);
                    let replacement_service = terraphim_hooks::ReplacementService::new(thesaurus);
                    let hook_result = replacement_service.replace_fail_open(command);

                    let mut output = input_value.clone();
                    let mut emitted_warning = false;

                    if hook_result.replacements > 0 {
                        if args.rewrite {
                            // Opt-in: actually substitute
                            if let Some(tool_input) = output.get_mut("tool_input")
                                && let Some(obj) = tool_input.as_object_mut()
                            {
                                obj.insert(
                                    "command".to_string(),
                                    serde_json::Value::String(hook_result.result.clone()),
                                );
                            }
                        } else {
                            // Suppressed: warn the user
                            if let Some(obj) = output.as_object_mut() {
                                let warnings = obj
                                    .entry("warnings".to_string())
                                    .or_insert(serde_json::Value::Array(vec![]));
                                if let Some(arr) = warnings.as_array_mut() {
                                    arr.push(serde_json::Value::String(format!(
                                        "command contained {} KG-replaceable substring(s); pass --rewrite to enable substitution",
                                        hook_result.replacements
                                    )));
                                }
                            }
                            emitted_warning = true;
                        }
                    }

                    if kg_validation.has_findings
                        && let Some(obj) = output.as_object_mut()
                    {
                        obj.insert(
                            "validations".to_string(),
                            serde_json::to_value(&kg_validation).unwrap_or_default(),
                        );
                    }

                    if emitted_warning
                        || (args.rewrite && hook_result.replacements > 0)
                        || kg_validation.has_findings
                    {
                        println!("{}", serde_json::to_string(&output)?);
                    } else {
                        // No changes, pass through
                        println!("{}", input_json);
                    }
                } else {
                    // No command to process
                    println!("{}", input_json);
                }
            } else {
                // Not a Bash command, pass through
                println!("{}", input_json);
            }
        }
        HookType::PostToolUse => {
            // Post-tool-use: validate output against checklist or connectivity
            let tool_result = input_value
                .get("tool_result")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            // Check connectivity of the output
            let connectivity = service.check_connectivity(&role_name, tool_result).await?;

            let output = serde_json::json!({
                "original": input_value,
                "validation": {
                    "connected": connectivity.connected,
                    "matched_terms": connectivity.matched_terms
                }
            });
            println!("{}", serde_json::to_string(&output)?);
        }
        HookType::PreCommit | HookType::PrepareCommitMsg => {
            // Extract commit message or diff
            let content = input_value
                .get("message")
                .or_else(|| input_value.get("diff"))
                .and_then(|v| v.as_str())
                .unwrap_or("");

            // Extract concepts from the content
            let matches = service.find_matches(&role_name, content).await?;
            let concepts: Vec<String> = matches.iter().map(|m| m.term.clone()).collect();

            let output = serde_json::json!({
                "original": input_value,
                "concepts": concepts,
                "concept_count": concepts.len()
            });
            println!("{}", serde_json::to_string(&output)?);
        }
    }

    Ok(())
}

async fn run_cache_command(sub: &CacheSub, config_path: Option<String>) -> Result<()> {
    use terraphim_persistence::DeviceStorage;

    match sub {
        CacheSub::Flush { role } => {
            let storage = DeviceStorage::instance().await?;

            if let Some(role_name) = role {
                // The persisted key follows the *thesaurus* name, which for a
                // role with a compiled automata path is not the role name
                // (terraphim-clients#460). Resolve both candidates and delete
                // them from every profile the thesaurus was written to.
                let config = TuiService::load_config(config_path, false).await?;
                let keys = cache_flush::role_thesaurus_keys(&config, role_name)?;

                let mut removed = 0usize;
                let mut unreachable: Vec<(String, String)> = Vec::new();
                for prefix in &keys.prefixes {
                    let outcome = cache_flush::delete_prefix_everywhere(storage, prefix).await?;
                    removed += outcome.removed;
                    unreachable.extend(outcome.unreachable_profiles);
                }

                if removed == 0 {
                    // A no-op must not claim success: the old code printed
                    // "Flushed cache for role" whether or not anything was
                    // removed.
                    println!(
                        "No cached thesaurus matched role '{}' (looked under {})",
                        role_name,
                        keys.prefixes.join(", ")
                    );
                } else {
                    println!(
                        "Flushed {} cache entr{} for role '{}'",
                        removed,
                        if removed == 1 { "y" } else { "ies" },
                        role_name
                    );
                }

                // Truthful reporting: a profile that could not be reached may
                // still hold a copy, and a thesaurus name that could not be
                // determined may hide one (terraphim-clients#514).
                for (profile, reason) in &unreachable {
                    eprintln!("Profile '{profile}' could not be reached: {reason}");
                }
                if let Some(reason) = &keys.undetermined {
                    eprintln!("{reason}");
                }
                if !unreachable.is_empty() || keys.undetermined.is_some() {
                    return Err(anyhow::anyhow!(
                        "The flush may be incomplete: {} profile(s) could not be reached{}. \
                         Re-run it once the profiles are reachable.",
                        unreachable.len(),
                        if keys.undetermined.is_some() {
                            ", and the thesaurus name of a remote automata file is not known"
                        } else {
                            ""
                        }
                    ));
                }
            } else {
                // Flush all thesaurus entries, from every profile: a thesaurus
                // is saved to all of them, so the fastest one is not the only
                // place a stale copy can live.
                let prefix = terraphim_persistence::thesaurus::PREFIX;
                let mut count = 0usize;
                let mut failures: Vec<(String, String, String)> = Vec::new();
                for (profile, store, _latency) in storage.profiles() {
                    let entries = match store.list(prefix).await {
                        Ok(entries) => entries,
                        Err(error) => {
                            eprintln!("Failed to list cache entries in '{profile}': {error}");
                            std::process::exit(1);
                        }
                    };
                    for path in entries {
                        if path.ends_with(".json") {
                            match store.delete(&path).await {
                                Ok(_) => count += 1,
                                Err(e) => {
                                    log::warn!("Failed to delete '{}': {}", path, e);
                                    failures.push((
                                        profile.to_string(),
                                        path.clone(),
                                        e.to_string(),
                                    ));
                                }
                            }
                        }
                    }
                }
                println!("Flushed {} cached thesaurus entries", count);
                if !failures.is_empty() {
                    for (profile, path, reason) in &failures {
                        eprintln!("Failed to delete '{path}' from profile '{profile}': {reason}");
                    }
                    return Err(anyhow::anyhow!(
                        "{} cached thesaurus entr{} could not be deleted; the flush is incomplete",
                        failures.len(),
                        if failures.len() == 1 { "y" } else { "ies" }
                    ));
                }
            }
            Ok(())
        }
        CacheSub::List => {
            let storage = DeviceStorage::instance().await?;
            let cached = cache_export::list_cached_thesauri(storage).await?;

            // Map the persisted keys back to the roles that own them, so the
            // listing shows which role a cached vocabulary belongs to. A
            // role's cache entries are every key under its prefix, one per
            // knowledge-graph source hash.
            let config = TuiService::load_config(config_path, false).await?;
            let mut role_for_prefix: Vec<(String, String)> = Vec::new();
            for (name, _) in TuiService::roles_with_info_of(&config) {
                if let Ok(keys) = cache_flush::role_thesaurus_keys(&config, &name) {
                    for prefix in keys.prefixes {
                        role_for_prefix.push((prefix, name.clone()));
                    }
                }
            }

            println!("{:<28} {:<44} {:>8}  SOURCE HASH", "ROLE", "KEY", "ENTRIES");
            for entry in &cached {
                let role = role_for_prefix
                    .iter()
                    .find(|(prefix, _)| entry.key.starts_with(prefix.as_str()))
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| "-".to_string());
                let hash = entry.source_hash.as_deref().unwrap_or("-");
                println!(
                    "{:<28} {:<44} {:>8}  {}",
                    role, entry.key, entry.entries, hash
                );
            }
            println!("{} cached thesaurus entries", cached.len());
            Ok(())
        }
        CacheSub::Export {
            role,
            all,
            out,
            dir,
        } => {
            if role.is_none() && !all {
                return Err(anyhow::anyhow!(
                    "Nothing to export: pass --role <name|shortname>, or --all --dir <dir>"
                ));
            }

            let config = TuiService::load_config(config_path.clone(), false).await?;
            let service = TuiService::new(config_path, false).await?;

            // Resolve the requested role by name or shortname; with --all, the
            // export covers every configured role.
            let targets: Vec<(String, String)> = match role.as_deref() {
                Some(query) => {
                    let resolved = service.resolve_role(Some(query)).await?;
                    let name = resolved.to_string();
                    let stem = role_file_stem(&config, &name);
                    vec![(name, stem)]
                }
                None => TuiService::roles_with_info_of(&config)
                    .into_iter()
                    .map(|(name, shortname)| {
                        let stem = shortname.unwrap_or_else(|| name.clone());
                        (name, stem)
                    })
                    .collect(),
            };

            if targets.is_empty() {
                eprintln!("No roles are configured, so there is nothing to export.");
                return Ok(());
            }

            for (name, stem) in &targets {
                let role_name = terraphim_types::RoleName::new(name);
                // `get_thesaurus` rebuilds the role's vocabulary from its
                // knowledge graph, so an export reflects an edited graph
                // without a prior search.
                let thesaurus = service.get_thesaurus(&role_name).await?;
                let json = cache_export::thesaurus_json(&thesaurus)?;

                let destination = match (out.as_deref(), dir.as_deref()) {
                    (Some("-"), _) | (None, None) => {
                        println!("{json}");
                        continue;
                    }
                    (Some(path), _) => std::path::PathBuf::from(path),
                    (None, Some(directory)) => {
                        std::path::PathBuf::from(directory).join(format!("{stem}.json"))
                    }
                };

                if let Some(parent) = destination.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("Failed to create {}", parent.display()))?;
                }
                std::fs::write(&destination, json)
                    .with_context(|| format!("Failed to write {}", destination.display()))?;
                println!("Exported role '{name}' to {}", destination.display());
            }
            Ok(())
        }
    }
}

/// The file name stem used for a role's export.
///
/// The shortname is the stable, machine-friendly identifier; the role name is
/// the fallback.
fn role_file_stem(config: &terraphim_config::Config, role_name: &str) -> String {
    TuiService::roles_with_info_of(config)
        .into_iter()
        .find(|(name, _)| name == role_name)
        .and_then(|(_, shortname)| shortname)
        .unwrap_or_else(|| role_name.to_string())
}

fn load_evolution() -> Result<terraphim_agent_evolution::AgentEvolutionSystem> {
    terraphim_agent::agent_store::AgentStore::for_cli()?.load_evolution()
}

#[cfg(feature = "shared-learning")]
async fn run_suggest_command(sub: SuggestSub) -> Result<()> {
    use learnings::suggest::{SuggestionMetrics, SuggestionMetricsEntry};
    use terraphim_agent::shared_learning::{SharedLearningStore, StoreConfig, SuggestionStatus};
    use terraphim_types::shared_learning::SuggestionStatus as Status;

    let store_config = StoreConfig::default();
    let store = SharedLearningStore::open(store_config)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to open shared learning store: {}", e))?;
    let metrics = SuggestionMetrics::new(SuggestionMetrics::default_path());

    match sub {
        SuggestSub::List { status, limit } => {
            let entries = if let Some(ref s) = status {
                let st: SuggestionStatus = s.parse().map_err(|e| anyhow::anyhow!("{}", e))?;
                store
                    .list_by_status(st)
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e))?
            } else {
                store
                    .list_pending()
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e))?
            };
            if entries.is_empty() {
                println!("No suggestions found.");
            } else {
                let display_count = limit.min(entries.len());
                println!("Suggestions ({} of {}):", display_count, entries.len());
                for entry in entries.iter().take(limit) {
                    let confidence = entry
                        .bm25_confidence
                        .map(|c| format!("{:.2}", c))
                        .unwrap_or_else(|| "N/A".to_string());
                    println!(
                        "  [{}] {} (confidence: {}, status: {})",
                        &entry.id[..entry.id.len().min(12)],
                        entry.title,
                        confidence,
                        entry.suggestion_status,
                    );
                }
            }
            Ok(())
        }
        SuggestSub::Show { id } => {
            let entry = store.get(&id).await.map_err(|e| anyhow::anyhow!("{}", e))?;
            println!("ID:          {}", entry.id);
            println!("Title:       {}", entry.title);
            println!("Status:      {}", entry.suggestion_status);
            println!("Trust Level: {}", entry.trust_level);
            println!("Source:      {} ({})", entry.source, entry.source_agent);
            println!("Created:     {}", entry.created_at.to_rfc3339());
            if let Some(ref reason) = entry.rejection_reason {
                println!("Reject Reason: {}", reason);
            }
            if let Some(c) = entry.bm25_confidence {
                println!("Confidence:  {:.4}", c);
            }
            println!("\n{}", entry.content);
            Ok(())
        }
        SuggestSub::Approve { id } => {
            learnings::suggest::approve(&store, &metrics, &id).await?;
            println!("Approved suggestion {}.", id);
            Ok(())
        }
        SuggestSub::Reject { id, reason } => {
            learnings::suggest::reject(&store, &metrics, &id, reason.as_deref()).await?;
            println!("Rejected suggestion {}.", id);
            Ok(())
        }
        SuggestSub::ApproveAll {
            min_confidence,
            dry_run,
        } => {
            let pending = store
                .list_pending()
                .await
                .map_err(|e| anyhow::anyhow!("{}", e))?;
            let to_approve: Vec<_> = pending
                .iter()
                .filter(|l| {
                    l.bm25_confidence
                        .map(|c| c >= min_confidence)
                        .unwrap_or(false)
                })
                .collect();
            if dry_run {
                println!(
                    "Would approve {} suggestions (confidence >= {}):",
                    to_approve.len(),
                    min_confidence
                );
                for entry in &to_approve {
                    println!(
                        "  [{}] {} ({:.2})",
                        &entry.id[..entry.id.len().min(12)],
                        entry.title,
                        entry.bm25_confidence.unwrap_or(0.0)
                    );
                }
                return Ok(());
            }
            let mut approved = 0usize;
            for entry in &to_approve {
                if store.approve(&entry.id).await.is_ok() {
                    let _ = metrics.append(SuggestionMetricsEntry {
                        id: entry.id.clone(),
                        status: Status::Approved,
                        confidence: entry.bm25_confidence.unwrap_or(0.0),
                        timestamp: chrono::Utc::now(),
                        title: entry.title.clone(),
                    });
                    approved += 1;
                }
            }
            println!("Approved {} suggestions.", approved);
            Ok(())
        }
        SuggestSub::RejectAll {
            max_confidence,
            dry_run,
        } => {
            let pending = store
                .list_pending()
                .await
                .map_err(|e| anyhow::anyhow!("{}", e))?;
            let to_reject: Vec<_> = pending
                .iter()
                .filter(|l| {
                    l.bm25_confidence
                        .map(|c| c <= max_confidence)
                        .unwrap_or(true)
                })
                .collect();
            if dry_run {
                println!(
                    "Would reject {} suggestions (confidence <= {}):",
                    to_reject.len(),
                    max_confidence
                );
                for entry in &to_reject {
                    println!(
                        "  [{}] {} ({:.2})",
                        &entry.id[..entry.id.len().min(12)],
                        entry.title,
                        entry.bm25_confidence.unwrap_or(0.0)
                    );
                }
                return Ok(());
            }
            let mut rejected = 0usize;
            for entry in &to_reject {
                if store.reject(&entry.id, None).await.is_ok() {
                    let _ = metrics.append(SuggestionMetricsEntry {
                        id: entry.id.clone(),
                        status: Status::Rejected,
                        confidence: entry.bm25_confidence.unwrap_or(0.0),
                        timestamp: chrono::Utc::now(),
                        title: entry.title.clone(),
                    });
                    rejected += 1;
                }
            }
            println!("Rejected {} suggestions.", rejected);
            Ok(())
        }
        SuggestSub::Metrics => {
            let summary = metrics.summary()?;
            println!("Suggestion Metrics:");
            println!("  Total:   {}", summary.total);
            println!("  Pending: {}", summary.pending);
            println!("  Approved: {}", summary.approved);
            println!("  Rejected: {}", summary.rejected);
            println!("  Approval Rate: {:.1}%", summary.approval_rate * 100.0);
            Ok(())
        }
        SuggestSub::SessionEnd { context } => {
            let pending = store
                .list_pending()
                .await
                .map_err(|e| anyhow::anyhow!("{}", e))?;
            let count = pending.len();
            if count == 0 {
                println!("[suggestions] No pending suggestions.");
                return Ok(());
            }
            let top = if let Some(ref ctx) = context {
                store
                    .suggest(ctx, "session-end", 1)
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e))
                    .ok()
                    .and_then(|v| v.into_iter().next())
            } else {
                pending.into_iter().next()
            };
            print!("[suggestions] {} suggestion(s) pending", count);
            if let Some(t) = top {
                println!(", top: '{}'", truncate_snippet(&t.title, 60));
            } else {
                println!();
            }
            println!("  Run `terraphim-agent learn suggest list` to review.");
            Ok(())
        }
    }
}

#[cfg(feature = "shared-learning")]
async fn run_shared_learning_command(
    sub: SharedLearningSub,
    config: &learnings::LearningCaptureConfig,
) -> Result<()> {
    use terraphim_agent::shared_learning::{
        SharedLearning, SharedLearningSource, SharedLearningStore, StoreConfig, TrustLevel,
    };

    let store_config = StoreConfig::default();
    let store = SharedLearningStore::open(store_config)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to open shared learning store: {}", e))?;

    match sub {
        SharedLearningSub::List { trust_level, limit } => {
            let learnings = if let Some(ref level_str) = trust_level {
                let level: TrustLevel = level_str.parse().map_err(|e| anyhow::anyhow!("{}", e))?;
                store
                    .list_by_trust_level(level)
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e))?
            } else {
                store
                    .list_all()
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e))?
            };

            if learnings.is_empty() {
                println!("No shared learnings found.");
            } else {
                let display_count = limit.min(learnings.len());
                println!(
                    "Shared learnings ({} of {}):",
                    display_count,
                    learnings.len()
                );
                for learning in learnings.iter().take(limit) {
                    println!(
                        "  [{}] {} -- {} ({})",
                        &learning.id[..learning.id.len().min(12)],
                        learning.title,
                        learning.trust_level,
                        learning.source,
                    );
                }
            }
            Ok(())
        }
        SharedLearningSub::Promote { id, to } => {
            let target: TrustLevel = to.parse().map_err(|e| anyhow::anyhow!("{}", e))?;

            match target {
                TrustLevel::L2 => {
                    store
                        .promote_to_l2(&id)
                        .await
                        .map_err(|e| anyhow::anyhow!("{}", e))?;
                    let fetched = store.get(&id).await.map_err(|e| anyhow::anyhow!("{}", e))?;
                    if fetched.trust_level != TrustLevel::L2 {
                        return Err(anyhow::anyhow!(
                            "Promote to L2 had no effect (current trust level: {}). \
                             Learning must be promotable to L2.",
                            fetched.trust_level
                        ));
                    }
                    println!("Promoted learning {} to L2 (Peer-Validated).", id);
                }
                TrustLevel::L3 => {
                    store
                        .promote_to_l3(&id)
                        .await
                        .map_err(|e| anyhow::anyhow!("{}", e))?;
                    let fetched = store.get(&id).await.map_err(|e| anyhow::anyhow!("{}", e))?;
                    if fetched.trust_level != TrustLevel::L3 {
                        return Err(anyhow::anyhow!(
                            "Promote to L3 had no effect (current trust level: {}).",
                            fetched.trust_level
                        ));
                    }
                    println!("Promoted learning {} to L3 (Human-Approved).", id);
                }
                TrustLevel::L1 => {
                    return Err(anyhow::anyhow!(
                        "Cannot promote to L1 -- learnings start at L1. Use l2 or l3."
                    ));
                }
                TrustLevel::L0 => {
                    return Err(anyhow::anyhow!(
                        "Cannot promote to L0 -- L0 is for extracted learnings only."
                    ));
                }
            }
            Ok(())
        }
        SharedLearningSub::Import => {
            use learnings::list_learnings;

            let storage_loc = config.storage_location();
            let local_learnings = list_learnings(&storage_loc, usize::MAX).unwrap_or_default();

            if local_learnings.is_empty() {
                println!("No local learnings found to import.");
                return Ok(());
            }

            let mut imported = 0;
            for local in &local_learnings {
                let title = if local.command.len() > 60 {
                    format!("{}...", &local.command[..60])
                } else {
                    local.command.clone()
                };

                let shared = SharedLearning::new(
                    title,
                    local.error_output.clone(),
                    SharedLearningSource::BashHook,
                    "cli-import".to_string(),
                )
                .with_original_command(local.command.clone())
                .with_error_context(local.error_output.clone())
                .with_keywords(local.tags.clone());

                let shared = if let Some(ref correction) = local.correction {
                    shared.with_correction(correction.clone())
                } else {
                    shared
                };
                let id = shared.id.clone();
                store
                    .insert(shared)
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e))?;
                store
                    .promote_to_l1(&id)
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e))?;
                imported += 1;
            }

            println!(
                "Imported {} local learning(s) into shared store at L1.",
                imported
            );
            Ok(())
        }
        SharedLearningSub::Sync => {
            use terraphim_agent::shared_learning::{
                GiteaWikiClient, GiteaWikiConfig, WikiSyncService,
            };

            let wiki_config = GiteaWikiConfig::from_env().map_err(|e| anyhow::anyhow!("{}", e))?;
            let client = GiteaWikiClient::new(wiki_config);
            let service = WikiSyncService::new(client);
            let learnings = store
                .list_all()
                .await
                .map_err(|e| anyhow::anyhow!("{}", e))?;

            if learnings.is_empty() {
                println!("No shared learnings to sync.");
                return Ok(());
            }

            let report = service.sync_batch(&learnings).await;
            println!("Wiki sync complete:");
            println!("  Total:   {}", report.total);
            println!("  Created: {}", report.created);
            println!("  Updated: {}", report.updated);
            println!("  Skipped: {}", report.skipped);
            println!("  Failed:  {}", report.failed);

            if report.failed > 0 {
                return Err(anyhow::anyhow!(
                    "Wiki sync finished with {} failure(s)",
                    report.failed
                ));
            }
            Ok(())
        }
        SharedLearningSub::Stats => {
            let all = store
                .list_all()
                .await
                .map_err(|e| anyhow::anyhow!("{}", e))?;

            let l1_count = all
                .iter()
                .filter(|l| l.trust_level == TrustLevel::L1)
                .count();
            let l2_count = all
                .iter()
                .filter(|l| l.trust_level == TrustLevel::L2)
                .count();
            let l3_count = all
                .iter()
                .filter(|l| l.trust_level == TrustLevel::L3)
                .count();

            println!("Shared Learning Statistics:");
            println!("  Total: {}", all.len());
            println!("  L1 (Unverified):      {}", l1_count);
            println!("  L2 (Peer-Validated):  {}", l2_count);
            println!("  L3 (Human-Approved):  {}", l3_count);

            if !all.is_empty() {
                let total_applied: u32 = all.iter().map(|l| l.quality.applied_count).sum();
                let total_effective: u32 = all.iter().map(|l| l.quality.effective_count).sum();
                let avg_success = if total_applied > 0 {
                    (total_effective as f64 / total_applied as f64) * 100.0
                } else {
                    0.0
                };
                println!("  Avg success rate:     {:.1}%", avg_success);
            }
            Ok(())
        }
        #[cfg(feature = "cross-agent-injection")]
        SharedLearningSub::Inject { min_trust, dry_run } => {
            use terraphim_agent::shared_learning::TrustLevel;
            use terraphim_agent::shared_learning::injector::{InjectorConfig, LearningInjector};

            let trust_level = min_trust
                .to_uppercase()
                .parse::<TrustLevel>()
                .unwrap_or(TrustLevel::L2);

            let config = InjectorConfig::default().with_min_trust_level(trust_level);
            let injector = LearningInjector::new(config);

            let result = injector.run_injection().await?;

            if dry_run {
                println!("Dry run - would inject {} learnings:", result.injected);
                for id in &result.injected_ids {
                    println!("  - {}", id);
                }
            } else {
                println!(
                    "Injection complete: {} injected, {} skipped (rejected), {} skipped (trust), {} skipped (context), {} skipped (exists)",
                    result.injected,
                    result.skipped_rejected,
                    result.skipped_trust,
                    result.skipped_context,
                    result.skipped_exists
                );
            }
            Ok(())
        }
    }
}

fn run_tui(server_url: Option<String>, transparent: bool) -> Result<()> {
    // Attempt to set up terminal for TUI
    let stdout = io::stdout();
    let backend = CrosstermBackend::new(stdout);

    // Try to enter raw mode and alternate screen
    // These operations can fail in non-interactive environments
    match enable_raw_mode() {
        Ok(()) => {
            // Successfully entered raw mode, proceed with TUI setup
            let mut stdout = io::stdout();
            if let Err(e) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
                // Clean up raw mode before returning error
                let _ = disable_raw_mode();
                return Err(anyhow::anyhow!(
                    "Failed to initialize terminal for interactive mode: {}. \
                     Try using 'repl' mode instead: terraphim-agent repl",
                    e
                ));
            }

            let mut terminal = match Terminal::new(backend) {
                Ok(t) => t,
                Err(e) => {
                    // Clean up before returning
                    let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
                    let _ = disable_raw_mode();
                    return Err(anyhow::anyhow!(
                        "Failed to create terminal: {}. \
                         Try using 'repl' mode instead: terraphim-agent repl",
                        e
                    ));
                }
            };

            let res = ui_loop(&mut terminal, server_url, transparent);

            // Always clean up terminal state
            let _ = disable_raw_mode();
            let _ = execute!(
                terminal.backend_mut(),
                LeaveAlternateScreen,
                DisableMouseCapture
            );
            let _ = terminal.show_cursor();

            res
        }
        Err(e) => {
            // Failed to enter raw mode - not a TTY
            Err(anyhow::anyhow!(
                "Terminal does not support raw mode (not a TTY?). \
                 Interactive mode requires a terminal. \
                 Try using 'repl' mode instead: terraphim-agent repl. \
                 Error: {}",
                e
            ))
        }
    }
}

#[allow(unused_variables)]
fn ui_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    server_url: Option<String>,
    transparent: bool,
) -> Result<()> {
    let mut input = String::new();
    let mut results: Vec<String> = Vec::new();
    let mut detailed_results: Vec<Document> = Vec::new();
    let mut terms: Vec<String> = Vec::new();
    let mut suggestions: Vec<String> = Vec::new();
    let mut current_role = String::from("Terraphim Engineer"); // Default to Terraphim Engineer
    let mut selected_result_index = 0;
    let mut view_mode = ViewMode::Search;
    let rt = tokio::runtime::Runtime::new()?;

    #[cfg(feature = "server")]
    let backend = {
        let effective_url = resolve_tui_server_url(server_url.as_deref());
        let api = ApiClient::new(effective_url.clone());
        ensure_tui_server_reachable(&rt, &api, &effective_url)?;
        tui_backend::TuiBackend::Remote(api)
    };

    #[cfg(not(feature = "server"))]
    let backend = {
        let service = rt.block_on(async { TuiService::new(None, false).await })?;
        tui_backend::TuiBackend::Local(service)
    };

    // Initialize terms from rolegraph (selected role)
    if let Ok(cfg) = rt.block_on(async { backend.get_config().await }) {
        current_role = cfg.selected_role.to_string();
        if let Ok(rg) = rt.block_on(async { backend.get_rolegraph_terms(&current_role).await }) {
            terms = rg;
        }
    }

    loop {
        terminal.draw(|f| {
            match view_mode {
                ViewMode::Search => {
                    let chunks = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(3), // input
                            Constraint::Length(5), // suggestions
                            Constraint::Min(3),    // results
                            Constraint::Length(3), // status
                        ])
                        .split(f.area());

                    let input_title = format!(
                        "Search [Role: {}] • Enter: search, Tab: autocomplete, Ctrl+r: switch role, q: quit",
                        current_role
                    );
                    let input_widget = Paragraph::new(Line::from(input.as_str())).block(
                        create_block(&input_title, transparent)
                    );
                    f.render_widget(input_widget, chunks[0]);

                    // Suggestions (fixed height 5)
                    let sug_items: Vec<ListItem> = suggestions
                        .iter()
                        .take(5)
                        .map(|s| ListItem::new(s.as_str()))
                        .collect();
                    let sug_list = List::new(sug_items)
                        .block(create_block("Suggestions", transparent));
                    f.render_widget(sug_list, chunks[1]);

                    let items: Vec<ListItem> = results.iter().enumerate().map(|(i, r)| {
                        let item = ListItem::new(r.as_str());
                        if i == selected_result_index {
                            item.style(Style::default().add_modifier(Modifier::REVERSED))
                        } else {
                            item
                        }
                    }).collect();
                    let list = List::new(items).block(create_block(
                        "Results • ↑↓: select, Enter: view details, Ctrl+s: summarize",
                        transparent,
                    ));
                    f.render_widget(list, chunks[2]);

                    let status_text = format!("Terraphim TUI • {} results • Mode: Search", results.len());
                    let status = Paragraph::new(Line::from(status_text))
                        .block(create_block("", transparent));
                    f.render_widget(status, chunks[3]);
                }
                ViewMode::ResultDetail => {
                    if selected_result_index < detailed_results.len() {
                        let doc = &detailed_results[selected_result_index];

                        let chunks = Layout::default()
                            .direction(Direction::Vertical)
                            .constraints([
                                Constraint::Length(3), // title
                                Constraint::Min(5),    // content
                                Constraint::Length(3), // status
                            ])
                            .split(f.area());

                        let title_widget = Paragraph::new(Line::from(doc.title.as_str()))
                            .block(create_block("Document Title", transparent))
                            .wrap(ratatui::widgets::Wrap { trim: true });
                        f.render_widget(title_widget, chunks[0]);

                        let content_text = if doc.body.is_empty() { "No content available" } else { &doc.body };
                        let content_widget = Paragraph::new(content_text)
                            .block(create_block(
                                "Content • Ctrl+s: summarize, Esc: back to search",
                                transparent,
                            ))
                            .wrap(ratatui::widgets::Wrap { trim: true });
                        f.render_widget(content_widget, chunks[1]);

                        let status_text = format!("Document Detail • ID: {} • URL: {}",
                                                doc.id,
                                                if doc.url.is_empty() { "N/A" } else { &doc.url });
                        let status = Paragraph::new(Line::from(status_text))
                            .block(create_block("", transparent));
                        f.render_widget(status, chunks[2]);
                    }
                }
            }
        })?;

        if event::poll(std::time::Duration::from_millis(50))?
            && let Event::Key(key) = event::read()?
        {
            match view_mode {
                ViewMode::Search => match map_search_key_event(key) {
                    TuiAction::Quit => break,
                    TuiAction::SearchOrOpen => {
                        let query = input.trim().to_string();
                        let backend = backend.clone();
                        let role = current_role.clone();
                        if !query.is_empty() {
                            if let Ok(docs) = rt.block_on(async move {
                                let q = SearchQuery {
                                    search_term: NormalizedTermValue::from(query.as_str()),
                                    search_terms: None,
                                    operator: None,
                                    skip: Some(0),
                                    limit: Some(10),
                                    role: Some(RoleName::new(&role)),
                                    layer: Layer::default(),
                                    include_pinned: false,
                                    min_quality: None,
                                };
                                backend.search(&q).await
                            }) {
                                let lines: Vec<String> = docs
                                    .iter()
                                    .map(|d| format!("{} {}", d.rank.unwrap_or_default(), d.title))
                                    .collect();
                                results = lines;
                                detailed_results = docs;
                                selected_result_index = 0;
                            }
                        } else if selected_result_index < detailed_results.len() {
                            view_mode = ViewMode::ResultDetail;
                        }
                    }
                    TuiAction::MoveUp => {
                        selected_result_index = selected_result_index.saturating_sub(1);
                    }
                    TuiAction::MoveDown => {
                        if selected_result_index + 1 < results.len() {
                            selected_result_index += 1;
                        }
                    }
                    TuiAction::Autocomplete => {
                        let query = input.trim();
                        if !query.is_empty() {
                            let backend = backend.clone();
                            let role = current_role.clone();
                            if let Ok(autocomplete_resp) =
                                rt.block_on(async move { backend.autocomplete(&role, query).await })
                            {
                                suggestions = autocomplete_resp.into_iter().take(5).collect();
                            }
                        }
                    }
                    TuiAction::SwitchRole => {
                        let backend = backend.clone();
                        if let Ok(cfg) = rt.block_on(async { backend.get_config().await }) {
                            let roles: Vec<String> =
                                cfg.roles.keys().map(|k| k.to_string()).collect();
                            if !roles.is_empty()
                                && let Some(current_idx) =
                                    roles.iter().position(|r| r == &current_role)
                            {
                                let next_idx = (current_idx + 1) % roles.len();
                                current_role = roles[next_idx].clone();
                                if let Ok(rg) = rt.block_on(async {
                                    backend.get_rolegraph_terms(&current_role).await
                                }) {
                                    terms = rg;
                                }
                            }
                        }
                    }
                    TuiAction::SummarizeSelection => {
                        #[cfg(feature = "llm")]
                        {
                            if selected_result_index < detailed_results.len() {
                                let doc = detailed_results[selected_result_index].clone();
                                let backend = backend.clone();
                                let role = current_role.clone();
                                if let Ok(Some(summary_text)) = rt.block_on(async move {
                                    backend.summarize(&doc, Some(&role)).await
                                }) && selected_result_index < results.len()
                                {
                                    results[selected_result_index] =
                                        format!("SUMMARY: {}", summary_text);
                                }
                            }
                        }
                    }
                    TuiAction::Backspace => {
                        input.pop();
                        update_local_suggestions(&input, &terms, &mut suggestions);
                    }
                    TuiAction::InsertChar(c) => {
                        input.push(c);
                        update_local_suggestions(&input, &terms, &mut suggestions);
                    }
                    TuiAction::None | TuiAction::BackToSearch | TuiAction::SummarizeDetail => {}
                },
                ViewMode::ResultDetail => match map_detail_key_event(key) {
                    TuiAction::BackToSearch => {
                        view_mode = ViewMode::Search;
                    }
                    TuiAction::SummarizeDetail => {
                        #[cfg(feature = "llm")]
                        {
                            if selected_result_index < detailed_results.len() {
                                let doc = detailed_results[selected_result_index].clone();
                                let backend = backend.clone();
                                let role = current_role.clone();
                                if let Ok(Some(summary_text)) = rt.block_on(async move {
                                    backend.summarize(&doc, Some(&role)).await
                                }) {
                                    let original_body = if detailed_results[selected_result_index]
                                        .body
                                        .is_empty()
                                    {
                                        "No content"
                                    } else {
                                        &detailed_results[selected_result_index].body
                                    };
                                    detailed_results[selected_result_index].body = format!(
                                        "SUMMARY:\n{}\n\nORIGINAL:\n{}",
                                        summary_text, original_body
                                    );
                                }
                            }
                        }
                    }
                    TuiAction::Quit => break,
                    TuiAction::None
                    | TuiAction::SearchOrOpen
                    | TuiAction::MoveUp
                    | TuiAction::MoveDown
                    | TuiAction::Autocomplete
                    | TuiAction::SwitchRole
                    | TuiAction::SummarizeSelection
                    | TuiAction::Backspace
                    | TuiAction::InsertChar(_) => {}
                },
            }
        }
    }
    Ok(())
}

fn update_local_suggestions(input: &str, terms: &[String], suggestions: &mut Vec<String>) {
    let needle = input
        .rsplit_once(' ')
        .map(|(_, w)| w)
        .unwrap_or(input)
        .to_lowercase();
    *suggestions = if needle.is_empty() {
        Vec::new()
    } else {
        let mut s: Vec<String> = terms
            .iter()
            .filter(|t| t.to_lowercase().contains(&needle))
            .take(50)
            .cloned()
            .collect();
        s.truncate(5);
        s
    };
}

#[cfg(test)]
mod pq_tls_tests {
    #[test]
    fn default_tls_provider_prefers_x25519mlkem768() {
        assert_eq!(
            rustls::crypto::aws_lc_rs::default_provider().kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }
}
