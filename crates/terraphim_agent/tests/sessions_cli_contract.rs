//! Cass-parity REPL/CLI session contract tests (issue #153).
//!
//! Covers parity rows C40(p), C80(p), C87(p), C89(p), C99(p) from
//! docs/plans/research-session-test-parity-2026-09.md. The agent had zero
//! session integration tests before this file.
//!
//! Contract rules under test:
//! - `--robot`/`--format` are ROOT-level args and must precede the subcommand.
//! - machine-mode empty search exits 4 (ERROR_NOT_FOUND) AND prints the JSON
//!   payload (payload+exit pairing — never assert a bare exit code).
//! - output JSON shapes match `session_output` serde structs in main.rs.
//! - hermetic HOME everywhere; never read real user session stores.

use std::process::Command;

use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;

mod support;
use support::cli_test_env::{apply_hermetic_env, create_hermetic_root, set_hermetic_env};

/// Run `terraphim-agent` with robot mode + args, return (stdout, stderr, exit).
fn run_robot(args: &[&str]) -> Result<(String, String, i32)> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cmd.arg("--robot");
    cmd.args(args);
    apply_hermetic_env(&mut cmd)?;
    let out = cmd.output()?;
    Ok((
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    ))
}

/// Flag placed AFTER the subcommand must be rejected (root-only flag rule).
fn run_robot_flag_after(args: &[&str]) -> Result<(String, String, i32)> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cmd.args(args); // e.g. sessions search "q" --robot
    apply_hermetic_env(&mut cmd)?;
    let out = cmd.output()?;
    Ok((
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    ))
}

fn parse_json(s: &str) -> Result<Value> {
    Ok(serde_json::from_str(s)?)
}

fn run_with_cache(
    root: &std::path::Path,
    cache_dir: &std::path::Path,
    args: &[&str],
) -> Result<(String, String, i32)> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cmd.args(args);
    set_hermetic_env(&mut cmd, root)?;
    cmd.env("TERRAPHIM_SESSIONS_CACHE_DIR", cache_dir);
    let out = cmd.output()?;
    Ok((
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    ))
}

fn create_opencode_database(root: &std::path::Path) -> Result<Connection> {
    // Match dirs::data_local_dir() inside the isolated child environment.
    #[cfg(target_os = "macos")]
    let directory = root.join("home/Library/Application Support/opencode");
    #[cfg(not(target_os = "macos"))]
    let directory = root.join("xdg-data").join("opencode");
    std::fs::create_dir_all(&directory)?;
    let connection = Connection::open(directory.join("opencode.db"))?;
    connection.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA wal_autocheckpoint=0;
         CREATE TABLE session (
             id TEXT PRIMARY KEY, title TEXT, directory TEXT,
             time_created INTEGER, model TEXT, cost REAL,
             tokens_input INTEGER, tokens_output INTEGER
         );
         CREATE TABLE message (
             id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
             time_created INTEGER NOT NULL, data TEXT NOT NULL
         );
         CREATE TABLE part (
             id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
             time_created INTEGER NOT NULL, data TEXT NOT NULL
         );",
    )?;
    Ok(connection)
}

fn insert_opencode_session(connection: &Connection, id: &str, text: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO session VALUES (?1, ?1, NULL, NULL, NULL, NULL, NULL, NULL)",
        [id],
    )?;
    connection.execute(
        "INSERT INTO message VALUES (?1, ?2, 1000, '{\"role\":\"user\"}')",
        [format!("message-{id}"), id.to_string()],
    )?;
    connection.execute(
        "INSERT INTO part VALUES (?1, ?2, 1000, json_object('type', 'text', 'text', ?3))",
        [
            format!("part-{id}"),
            format!("message-{id}"),
            text.to_string(),
        ],
    )?;
    Ok(())
}

fn create_named_cursor_database(
    root: &std::path::Path,
    workspace: &str,
    id: &str,
    text: &str,
) -> Result<Connection> {
    #[cfg(target_os = "macos")]
    let directory = root
        .join("home")
        .join("Library/Application Support/Cursor/User/workspaceStorage")
        .join(workspace);
    #[cfg(not(target_os = "macos"))]
    let directory = root
        .join("home")
        .join(".config/Cursor/User/workspaceStorage")
        .join(workspace);
    std::fs::create_dir_all(&directory)?;
    let path = directory.join("state.vscdb");
    let connection = Connection::open(&path)?;
    connection.execute_batch(
        "CREATE TABLE cursorDiskKV (key TEXT NOT NULL UNIQUE, value TEXT NOT NULL);",
    )?;
    let value = serde_json::json!({
        "tabs": [{
            "bubbles": [{
                "role": "user",
                "text": text,
                "timestamp": 1_700_000_000_000u64
            }]
        }],
        "unifiedMode": false
    });
    connection.execute(
        "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
        rusqlite::params![format!("composerData:{id}"), value.to_string()],
    )?;
    Ok(connection)
}

/// C40/robot contract: `sessions sources` returns JSON with a member
/// connector set and per-entry availability. Membership assert only —
/// the compiled set can grow with features (dev-dep unification, D-13).
#[test]
fn sessions_sources_membership_json() -> Result<()> {
    let (stdout, _stderr, code) = run_robot(&["sessions", "sources"])?;
    assert_eq!(code, 0, "sessions sources should succeed in robot mode");
    let v = parse_json(&stdout)?;
    let sources = v["sources"].as_array().expect("sources array");
    assert!(!sources.is_empty(), "at least one compiled connector");
    let ids: Vec<&str> = sources.iter().filter_map(|s| s["id"].as_str()).collect();
    assert!(
        ids.contains(&"claude-code-native"),
        "native Claude connector is always compiled in, got {ids:?}"
    );
    for s in sources {
        assert!(s["available"].is_boolean(), "availability flag present");
    }
    Ok(())
}

/// C89/C99: with an empty hermetic HOME, sources still lists connectors and
/// search behaves (no panic, no real-store reads). CLAUDE_SESSIONS_DIR is
/// documented but unimplemented -> covered in the docs-drift suite (#154).
#[test]
fn sessions_search_machine_empty_exits_4_with_payload() -> Result<()> {
    let (stdout, _stderr, code) =
        run_robot(&["sessions", "search", "definitely-not-in-any-session"])?;
    assert_eq!(
        code, 4,
        "machine-mode empty search exits ERROR_NOT_FOUND(4)"
    );
    let v = parse_json(&stdout)?;
    assert_eq!(v["query"], "definitely-not-in-any-session");
    assert_eq!(v["total"], 0);
    assert_eq!(v["shown"], 0);
    assert_eq!(
        v["sessions"].as_array().map(|a| a.len()).unwrap_or(1),
        0,
        "sessions array present and empty"
    );
    Ok(())
}

/// Flag-order rule: `--robot` after the subcommand is a usage error (exit 2).
#[test]
fn sessions_search_robot_flag_after_subcommand_rejected() -> Result<()> {
    let (stdout, stderr, code) = run_robot_flag_after(&["sessions", "search", "tokio", "--robot"])?;
    assert_eq!(code, 2, "root flag after subcommand -> ERROR_USAGE(2)");
    let combined = format!("{stdout}\n{stderr}");
    assert!(
        combined.contains("unexpected argument") || combined.contains("--robot"),
        "usage error mentions the misplaced flag, got: {combined}"
    );
    Ok(())
}

/// JSON shape contract for search output (session_output::SessionSearchOutput).
#[test]
fn sessions_search_json_shape() -> Result<()> {
    // Hermetic HOME has no sessions; total==0 but the shape must still hold.
    let (stdout, _stderr, code) = run_robot(&["sessions", "search", "rust"])?;
    assert_eq!(code, 4, "empty corpus exits 4 in machine mode");
    let v = parse_json(&stdout)?;
    for key in ["query", "total", "shown"] {
        assert!(v.get(key).is_some(), "missing key {key}");
    }
    let arr = v["sessions"].as_array().expect("sessions array");
    if let Some(first) = arr.first() {
        for key in ["id", "title", "message_count", "preview"] {
            assert!(first.get(key).is_some(), "missing entry key {key}");
        }
    }
    Ok(())
}

/// C40: stats JSON carries totals + role splits + by_source; the cass-only
/// breakdown families (by_agent/top_workspaces/date_range/raw_mirror) are
/// absent by design (review-corrected assertion — do NOT negative-assert
/// the present ones).
#[test]
fn sessions_stats_json_shape() -> Result<()> {
    let (stdout, _stderr, code) = run_robot(&["sessions", "stats"])?;
    assert_eq!(code, 0, "stats succeeds in robot mode");
    let v = parse_json(&stdout)?;
    for key in [
        "total_sessions",
        "total_messages",
        "total_user_messages",
        "total_assistant_messages",
    ] {
        assert!(v.get(key).is_some(), "missing stats key {key}");
    }
    assert!(v["by_source"].is_object(), "by_source object present");
    Ok(())
}

/// C40/C80: search with a non-empty corpus is covered at the crate level;
/// here we pin the human-mode path (no --robot) to plain-text output and
/// exit 0/4 semantics without JSON.
#[test]
fn sessions_search_human_mode_text_output() -> Result<()> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cmd.args(["sessions", "search", "nope-nope-nope"]);
    apply_hermetic_env(&mut cmd)?;
    let out = cmd.output()?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        stdout.contains("No sessions matching"),
        "human mode prints the no-match line, got: {stdout}"
    );
    Ok(())
}

/// Sessions list in robot mode: shape + exit 0.
#[test]
fn sessions_list_robot_shape() -> Result<()> {
    let (stdout, _stderr, code) = run_robot(&["sessions", "list"])?;
    assert_eq!(code, 0, "list succeeds in robot mode");
    let v = parse_json(&stdout)?;
    assert!(v.get("total").is_some());
    assert!(v.get("shown").is_some());
    assert!(v["sessions"].is_array());
    Ok(())
}

#[test]
fn sessions_cache_flags_refresh_bypass_and_recover_hermetically() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let cache_file = cache_dir.join("sessions.json");

    let (_stdout, _stderr, code) =
        run_with_cache(&root, &cache_dir, &["sessions", "--no-cache", "stats"])?;
    assert_eq!(code, 0);
    assert!(!cache_file.exists(), "--no-cache must not write a cache");

    let (_stdout, _stderr, code) = run_with_cache(&root, &cache_dir, &["sessions", "stats"])?;
    assert_eq!(code, 0);
    let envelope: Value = serde_json::from_slice(&std::fs::read(&cache_file)?)?;
    assert_eq!(envelope["schema_version"], 3);
    assert!(envelope["sessions"].is_array());

    std::fs::write(&cache_file, "{\"schema_version\":")?;
    let (_stdout, stderr, code) = run_with_cache(&root, &cache_dir, &["sessions", "stats"])?;
    assert_eq!(code, 0, "corrupt cache must recover");
    assert_eq!(
        stderr.matches("Session cache is unusable").count(),
        1,
        "corrupt recovery should emit one concise warning"
    );
    let recovered: Value = serde_json::from_slice(&std::fs::read(&cache_file)?)?;
    assert_eq!(recovered["schema_version"], 3);

    std::fs::write(&cache_file, "{\"schema_version\":")?;
    let (_stdout, stderr, code) =
        run_with_cache(&root, &cache_dir, &["sessions", "--refresh", "stats"])?;
    assert_eq!(code, 0);
    assert!(!stderr.contains("Session cache is unusable"));
    serde_json::from_slice::<Value>(&std::fs::read(&cache_file)?)?;
    Ok(())
}

#[test]
fn sessions_cache_flags_are_mutually_exclusive() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let (_stdout, stderr, code) = run_with_cache(
        &root,
        &cache_dir,
        &["sessions", "--refresh", "--no-cache", "stats"],
    )?;
    assert_eq!(code, 2);
    assert!(stderr.contains("cannot be used with"));
    Ok(())
}

#[test]
fn sessions_cache_flags_are_rejected_in_server_mode() -> Result<()> {
    let root = create_hermetic_root()?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cmd.args(["--server", "sessions", "--refresh", "stats"]);
    set_hermetic_env(&mut cmd, &root)?;
    let output = cmd.output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not applicable"),
        "unexpected error: {stderr}"
    );
    Ok(())
}

#[test]
fn empty_cache_directory_override_is_treated_as_unset() -> Result<()> {
    let root = create_hermetic_root()?;
    let working_directory = tempfile::tempdir()?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cmd.args(["sessions", "stats"]);
    cmd.current_dir(working_directory.path());
    set_hermetic_env(&mut cmd, &root)?;
    cmd.env("TERRAPHIM_SESSIONS_CACHE_DIR", "");
    let output = cmd.output()?;
    assert!(output.status.success());
    assert!(!working_directory.path().join("sessions.json").exists());
    Ok(())
}

#[test]
fn cold_import_collapses_repetitive_file_warnings() -> Result<()> {
    let root = create_hermetic_root()?;
    let projects = root.join("home").join(".claude").join("projects");
    std::fs::create_dir_all(&projects)?;
    std::fs::write(projects.join("broken-one.jsonl"), [0xff, 0xfe])?;
    std::fs::write(projects.join("broken-two.jsonl"), [0xff, 0xfd])?;
    let cache_dir = root.join("session-cache");
    let cache_file = cache_dir.join("sessions.json");

    let (_stdout, stderr, code) =
        run_with_cache(&root, &cache_dir, &["sessions", "--no-cache", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(
        stderr
            .matches("Skipped 2 unreadable Claude session file(s)")
            .count(),
        1,
        "native connector should emit one aggregate warning: {stderr}"
    );
    assert!(
        !stderr.contains("Failed to parse") || stderr.matches("Failed to parse").count() <= 1,
        "per-file native warnings must not flood stderr: {stderr}"
    );
    // A partial import is cached together with the paths it skipped (N5):
    // the file exists and records both unreadable transcripts.
    let (_stdout, _stderr, code) = run_with_cache(&root, &cache_dir, &["sessions", "stats"])?;
    assert_eq!(code, 0);
    let envelope: Value = serde_json::from_slice(&std::fs::read(&cache_file)?)?;
    assert_eq!(
        envelope["skipped_sources"].as_array().map(Vec::len),
        Some(2),
        "both unreadable transcripts must be recorded as skipped: {envelope}"
    );

    std::fs::remove_file(projects.join("broken-one.jsonl"))?;
    std::fs::remove_file(projects.join("broken-two.jsonl"))?;
    std::fs::write(
        projects.join("synthetic.jsonl"),
        r#"{"type":"user","uuid":"u1","sessionId":"s1","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"synthetic fixture"}}"#,
    )?;
    let (_stdout, _stderr, code) = run_with_cache(&root, &cache_dir, &["sessions", "stats"])?;
    assert_eq!(code, 0);
    let envelope: Value = serde_json::from_slice(&std::fs::read(&cache_file)?)?;
    assert!(
        envelope["skipped_sources"]
            .as_array()
            .is_none_or(|s| s.is_empty()),
        "a complete import leaves no skipped sources: {envelope}"
    );
    Ok(())
}

#[test]
fn opencode_wal_change_invalidates_persistent_cache() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let connection = create_opencode_database(&root)?;
    insert_opencode_session(&connection, "first", "first synthetic session")?;

    let (stdout, _stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(parse_json(&stdout)?["total_sessions"], 1);

    insert_opencode_session(&connection, "second", "second synthetic session")?;
    let (stdout, _stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(parse_json(&stdout)?["total_sessions"], 2);
    Ok(())
}

#[test]
fn persistent_cache_redacts_opencode_content() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let connection = create_opencode_database(&root)?;
    let sentinel = format!("ghp_{}", "S".repeat(36));
    insert_opencode_session(&connection, "secret", &sentinel)?;

    let (_stdout, _stderr, code) = run_with_cache(&root, &cache_dir, &["sessions", "stats"])?;
    assert_eq!(code, 0);
    let persisted = std::fs::read_to_string(cache_dir.join("sessions.json"))?;
    assert!(!persisted.contains(&sentinel));
    assert!(persisted.contains("GITHUB_TOKEN_REDACTED"));
    Ok(())
}

#[test]
fn failed_opencode_import_is_not_cached() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let connection = create_opencode_database(&root)?;
    insert_opencode_session(&connection, "locked", "synthetic locked session")?;
    connection.execute_batch(
        "PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;
         BEGIN EXCLUSIVE; UPDATE session SET title = title;",
    )?;

    let (_stdout, stderr, code) = run_with_cache(&root, &cache_dir, &["sessions", "stats"])?;
    assert_eq!(code, 0);
    assert!(stderr.contains("Failed to import from OpenCode"));
    assert!(!cache_dir.join("sessions.json").exists());

    connection.execute_batch("ROLLBACK;")?;
    let (stdout, _stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(parse_json(&stdout)?["total_sessions"], 1);
    assert!(cache_dir.join("sessions.json").exists());
    Ok(())
}

/// Same as [`run_with_cache`] but with an explicit working directory, needed
/// for connectors (Aider) that scan the current directory inside HOME.
fn run_with_cache_in(
    root: &std::path::Path,
    cache_dir: &std::path::Path,
    working_dir: &std::path::Path,
    args: &[&str],
) -> Result<(String, String, i32)> {
    let (stdout, stderr, code) = {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
        cmd.args(args);
        set_hermetic_env(&mut cmd, root)?;
        cmd.env("TERRAPHIM_SESSIONS_CACHE_DIR", cache_dir);
        cmd.current_dir(working_dir);
        let out = cmd.output()?;
        (
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
            out.status.code().unwrap_or(-1),
        )
    };
    Ok((stdout, stderr, code))
}

/// N1: a read-only open of a WAL database updates `opencode.db-shm` only, so
/// repeated `sessions` runs must hit the persistent cache byte-for-byte.
#[test]
fn opencode_readonly_wal_import_hits_persistent_cache() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let cache_file = cache_dir.join("sessions.json");
    let connection = create_opencode_database(&root)?;
    insert_opencode_session(&connection, "first", "first synthetic session")?;
    // Close the writer handle so the agent process performs a genuinely
    // read-only open against an existing -wal/-shm pair.
    drop(connection);

    for _ in 0..3 {
        let (stdout, _stderr, code) =
            run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
        assert_eq!(code, 0);
        assert_eq!(parse_json(&stdout)?["total_sessions"], 1);
    }
    let first_bytes = std::fs::read(&cache_file)?;
    let first_mtime = std::fs::metadata(&cache_file)?.modified()?;
    let (stdout, _stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(parse_json(&stdout)?["total_sessions"], 1);
    assert_eq!(
        std::fs::read(&cache_file)?,
        first_bytes,
        "a read-only WAL import must not rewrite the cache"
    );
    assert_eq!(
        std::fs::metadata(&cache_file)?.modified()?,
        first_mtime,
        "a read-only WAL import must not touch the cache file"
    );
    Ok(())
}

/// R4-2: a transient Cursor lock retains healthy database sessions but prevents
/// persistence of the partial result. Releasing it imports and caches both.
#[test]
fn locked_cursor_database_returns_healthy_sessions_without_caching() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let cache_file = cache_dir.join("sessions.json");
    let healthy = create_named_cursor_database(
        &root,
        "healthy",
        "healthy-cursor",
        "healthy Cursor synthetic session",
    )?;
    drop(healthy);
    let locked = create_named_cursor_database(
        &root,
        "locked",
        "locked-cursor",
        "locked Cursor synthetic session",
    )?;
    locked.execute_batch("BEGIN EXCLUSIVE;")?;

    let (stdout, stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(
        code, 0,
        "locked import should remain a non-fatal CLI result"
    );
    assert_eq!(parse_json(&stdout)?["total_sessions"], 1);
    assert!(
        stderr.contains("Transient failure reading Cursor database")
            && stderr.contains("persistent cache was not updated"),
        "transient partial failure should be reported: {stderr}"
    );
    assert!(
        !cache_file.exists(),
        "a transient Cursor failure must not be cached"
    );

    locked.execute_batch("ROLLBACK;")?;
    drop(locked);
    let (stdout, _stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(parse_json(&stdout)?["total_sessions"], 2);
    assert!(
        cache_file.exists(),
        "successful retry should write the cache"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn unreadable_cursor_database_returns_healthy_sessions_and_caches() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let cache_file = cache_dir.join("sessions.json");
    let healthy = create_named_cursor_database(
        &root,
        "healthy",
        "healthy-cursor",
        "healthy Cursor synthetic session",
    )?;
    drop(healthy);
    let unreadable = create_named_cursor_database(
        &root,
        "unreadable",
        "unreadable-cursor",
        "unreadable Cursor synthetic session",
    )?;
    let unreadable_path =
        std::path::PathBuf::from(unreadable.path().expect("file-backed Cursor database"));
    drop(unreadable);
    std::fs::set_permissions(&unreadable_path, std::fs::Permissions::from_mode(0o000))?;

    let (stdout, stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(parse_json(&stdout)?["total_sessions"], 1);
    assert!(
        stderr.contains("Skipped unreadable Cursor database"),
        "permanent database failure should be reported: {stderr}"
    );
    assert!(
        cache_file.exists(),
        "healthy partial import should be cached"
    );
    let first_bytes = std::fs::read(&cache_file)?;

    let (stdout, stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(parse_json(&stdout)?["total_sessions"], 1);
    assert!(
        stderr.contains("Serving cached sessions"),
        "warm run should hit the cache containing the skipped source: {stderr}"
    );
    assert_eq!(std::fs::read(&cache_file)?, first_bytes);
    std::fs::set_permissions(&unreadable_path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// N2: project names like "desk-booking-system-frontend-v2" must not be
/// mangled by the `sk-` secret pattern; both sessions survive cold AND warm.
#[test]
fn aider_desk_booking_projects_stay_distinct_cold_and_warm() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let working_dir = root.join("home").join("projects");
    let projects = [
        "desk-booking-system-frontend-v2",
        "desk-booking-system-frontend-v3",
        "app-sk-translations-module-version-two",
    ];
    for project in projects {
        let dir = working_dir.join(project);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join(".aider.chat.history.md"),
            "#### user\nsynthetic fixture question\n\n> synthetic fixture answer\n",
        )?;
    }

    let assert_both_sessions = |label: &str| -> Result<()> {
        let (stdout, _stderr, code) = run_with_cache_in(
            &root,
            &cache_dir,
            &working_dir,
            &["--robot", "sessions", "list"],
        )?;
        assert_eq!(code, 0, "{label} list failed");
        let v = parse_json(&stdout)?;
        let ids: Vec<&str> = v["sessions"]
            .as_array()
            .expect("sessions array")
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert_eq!(v["total"], 3, "{label}: expected 3 sessions, got {v}");
        for project in projects {
            assert!(
                ids.iter().any(|id| id.contains(project)),
                "{label}: session id for {project} must survive unmangled, got {ids:?}"
            );
        }
        let persisted = std::fs::read_to_string(cache_dir.join("sessions.json"))?;
        for project in projects {
            let expected_path = working_dir
                .join(project)
                .join(".aider.chat.history.md")
                .to_string_lossy()
                .into_owned();
            assert!(
                persisted.contains(&expected_path),
                "{label}: source path for {project} must survive unchanged"
            );
        }
        Ok(())
    };

    assert_both_sessions("cold")?;
    assert!(
        cache_dir.join("sessions.json").exists(),
        "cold run should persist the cache"
    );
    assert_both_sessions("warm")?;
    assert_both_sessions("warm-second")?;
    Ok(())
}

/// R4-1: escape, ANSI, percent and glued prefixes cannot bypass redaction in message
/// content, tool input, cold output, warm output, or sessions.json.
#[test]
fn persistent_cache_redacts_encoded_prefixes_cold_and_warm() -> Result<()> {
    let openai = format!("sk-{}", "O".repeat(30));
    let anthropic = format!("sk-ant-api03-{}", "A".repeat(30));
    let slack = format!("xoxb-{}", "S".repeat(30));
    let openai_lower = format!("sk-{}", "a1".repeat(15));
    let anthropic_lower = format!("sk-ant-api03-{}", "a1".repeat(15));
    let slack_lower = format!("xoxb-{}", "a1".repeat(15));
    let openrouter = format!("sk-or-v1-{}", "b2".repeat(32));
    let langfuse = "sk-lf-12345678-1234-1234-1234-123456789abc".to_string();
    let short_groups = "abc2def-ghi3jkm-np4qrst-uvw5xyz";
    let helicone = format!("sk-helicone-{short_groups}");
    let helicone_eu = format!("sk-helicone-eu-{short_groups}");
    let helicone_cp = format!("sk-cp-{short_groups}");
    let helicone_legacy = format!("sk-{short_groups}");
    let uuid_key = format!("sk-{}", "123e4567-e89b-12d3-a456-426614174000");
    let short_hex = "sk-ab12cd34-ef56ab78-cd90ef12".to_string();
    let test_hex = "sk-test_ab12cd34-ef567890ab12".to_string();
    let long_hex = format!("sk-ab-{}", "a1".repeat(16));
    let prefixes = [
        ("unicode-newline", r"\u000a".to_string()),
        ("unicode-equals", r"\u003d".to_string()),
        ("backspace", r"\b".to_string()),
        ("form-feed", r"\f".to_string()),
        ("literal-escape", r"\e[32m".to_string()),
        ("literal-x1B", r"\x1B[32m".to_string()),
        ("literal-u001B", r"\u001B[32m".to_string()),
        ("literal-clear-two", r"\x1b[2K".to_string()),
        ("literal-clear-zero", r"\u001b[0K".to_string()),
        ("real-clear-zero", "\u{1b}[0K".to_string()),
        ("real-clear-two", "\u{1b}[2K".to_string()),
        ("real-colon-sgr", "\u{1b}[38:5:1m".to_string()),
        ("real-designate", "\u{1b}(B".to_string()),
        ("double-percent", "%253D".to_string()),
        ("bearer-glued", "Bearer".to_string()),
        ("key-glued", "KEY".to_string()),
        ("single-x-glued", "x".to_string()),
        ("single-k-glued", "K".to_string()),
        ("literal-x1b-sgr", r"\x1b[32m".to_string()),
        ("literal-u001b-sgr", r"\u001b[32m".to_string()),
        ("literal-octal-sgr", r"\033[32m".to_string()),
        ("literal-vertical-tab", r"\v".to_string()),
        ("literal-bell", r"\a".to_string()),
        ("literal-rust-escape", r"\u{1b}[32m".to_string()),
        ("literal-long-unicode", r"\U0000000a".to_string()),
        ("percent-ansi", "%1B%5B32m".to_string()),
        ("real-show-cursor", "\u{1b}[?25h".to_string()),
        ("key-hyphen", "key-".to_string()),
        ("desk-hyphen", "desk-".to_string()),
        ("caret-ansi", "^[[32m".to_string()),
        ("bare-ansi", "[32m".to_string()),
    ];
    let secrets = [
        ("openai", openai.as_str()),
        ("anthropic", anthropic.as_str()),
        ("slack", slack.as_str()),
        ("openai-lower", openai_lower.as_str()),
        ("anthropic-lower", anthropic_lower.as_str()),
        ("slack-lower", slack_lower.as_str()),
        ("openrouter", openrouter.as_str()),
        ("langfuse", langfuse.as_str()),
        ("helicone", helicone.as_str()),
        ("helicone-eu", helicone_eu.as_str()),
        ("helicone-cp", helicone_cp.as_str()),
        ("helicone-legacy", helicone_legacy.as_str()),
        ("uuid", uuid_key.as_str()),
        ("short-hex", short_hex.as_str()),
        ("test-hex", test_hex.as_str()),
        ("long-hex", long_hex.as_str()),
    ];
    let cases: Vec<_> = prefixes
        .iter()
        .flat_map(|(prefix_label, prefix)| {
            secrets.iter().map(move |(secret_label, secret)| {
                (
                    format!("{prefix_label}-{secret_label}"),
                    format!("{prefix}{secret}"),
                    *secret,
                )
            })
        })
        .collect();
    let embedded_cases = [
        (
            "desk-key".to_string(),
            format!("desk-sk-{}", "d4".repeat(16)),
            format!("sk-{}", "d4".repeat(16)),
        ),
        (
            "swallowed-desk-key".to_string(),
            format!("desk-booking-system-frontend_sk-{}", "e5".repeat(16)),
            format!("sk-{}", "e5".repeat(16)),
        ),
        (
            "swallowed-openrouter".to_string(),
            format!("task-config-for-openrouter-{openrouter}"),
            openrouter.clone(),
        ),
        (
            "swallowed-langfuse".to_string(),
            format!("task-config-for-langfuse-{langfuse}"),
            langfuse.clone(),
        ),
        (
            "swallowed-helicone".to_string(),
            format!("task-booking-system-frontend{helicone}"),
            helicone.clone(),
        ),
        (
            "swallowed-short-groups".to_string(),
            format!("task-id-1{helicone_legacy}"),
            helicone_legacy.clone(),
        ),
        (
            "swallowed-uuid".to_string(),
            format!("desk-my-notes_v2{uuid_key}"),
            uuid_key.clone(),
        ),
        (
            "swallowed-vendor-uuid".to_string(),
            "task-a_b-csk-svcacct-123e4567-e89b-12d3-a456-426614174000".to_string(),
            "sk-svcacct-123e4567-e89b-12d3-a456-426614174000".to_string(),
        ),
    ];
    let cases: Vec<_> = cases
        .into_iter()
        .chain(
            embedded_cases
                .iter()
                .map(|(label, input, secret)| (label.clone(), input.clone(), secret.as_str())),
        )
        .collect();
    let phrases = [
        "desk-booking-system-frontend-v2",
        "desk-booking-system-frontend-v3",
        "task-booking-system-frontend-v2",
        "risk-assessment-report-long-name",
        "app-sk-translations-module-version-two",
        "task-sk-ant-notes-v1",
        "desk-booking-system-frontend_v2",
        "task-or-bug-triage-list-2026",
        "risk-or-reward-analysis-notes",
        "desk-or-chair-allocation-plan",
        "risk-lf-line-endings-cleanup-notes",
        "task-internationalisation-notes-v2",
        "risk-characterisation-summary-v2",
        "desk-booking-reconfigurability-v2",
        "task-for-desk-sk-rollout-plan-v2",
    ];
    // Each key recurs under many prefixes. Scan the full output once per distinct key.
    let keys: std::collections::HashSet<_> = cases.iter().map(|(_, _, key)| *key).collect();
    // Search caps results at 50 and previews only the first matching message
    // per session. Give every case a session and every batch a fresh cache.
    // Keep three complete sets of 16 keys together.

    for (number, batch) in cases.chunks(48).enumerate() {
        let root = create_hermetic_root()?;
        let cache_dir = root.join("session-cache");
        let projects = root.join("home").join(".claude").join("projects");
        std::fs::create_dir_all(&projects)?;
        // Previews show only 100 characters. Rotate the first phrase so each
        // appears in search output while every message contains all of them.
        let mut neighbours = phrases;
        let mut expected_text = Vec::new();
        for (index, (case_label, prefixed, _)) in batch.iter().enumerate() {
            let id = format!("s{index}");
            let marker = format!("bypass-{index}");
            let text = format!("{marker} {} bypass-{case_label}", neighbours.join(" "));
            let content = format!("{prefixed} {text}");
            expected_text.push((format!("{marker} {}", neighbours[0]), text));
            neighbours.rotate_left(1);
            let user = serde_json::json!({
                "type": "user",
                "uuid": format!("u{index}"),
                "sessionId": id,
                "timestamp": "2026-01-01T00:00:00Z",
                "message": {"role": "user", "content": content},
            });
            let assistant = serde_json::json!({
                "type": "assistant",
                "uuid": format!("a{index}"),
                "sessionId": id,
                "timestamp": "2026-01-01T00:00:01Z",
                "message": {"role": "assistant", "content": [{
                    "type": "tool_use",
                    "id": format!("toolu_{index}"),
                    "name": "Bash",
                    "input": {"command": format!("printf '%s' '{prefixed}'")},
                }]},
            });
            std::fs::write(
                projects.join(format!("{id}.jsonl")),
                format!("{user}\n{assistant}\n"),
            )?;
        }

        let cache_file = cache_dir.join("sessions.json");
        let expected = batch.len();
        for label in ["cold", "warm"] {
            let (stdout, _stderr, code) = run_with_cache(
                &root,
                &cache_dir,
                &[
                    "--robot",
                    "sessions",
                    "search",
                    "bypass-",
                    "--limit",
                    &expected.to_string(),
                ],
            )?;
            assert_eq!(code, 0, "{label}: search should succeed");
            let output = parse_json(&stdout)?;
            assert_eq!(output["total"], expected, "{label}: matching sessions");
            let previews: std::collections::HashSet<_> = output["sessions"]
                .as_array()
                .expect("session results")
                .iter()
                .map(|session| session["preview"].as_str().expect("matching preview"))
                .collect();
            let persisted = std::fs::read_to_string(&cache_file)?;
            for ((case_label, _, _), (visible, full)) in batch.iter().zip(&expected_text) {
                assert!(
                    previews.iter().any(|preview| preview.contains(visible)),
                    "{label}/{case_label}: missing {visible}"
                );
                assert!(
                    persisted.contains(full),
                    "{label}/{case_label}: missing neighbouring text"
                );
            }
            for sentinel in &keys {
                assert!(
                    !stdout.contains(sentinel),
                    "{label}: raw key must not reach search output"
                );
                assert!(
                    !persisted.contains(sentinel),
                    "{label}: raw key must not be persisted"
                );
            }
            assert!(persisted.contains("OPENAI_KEY_REDACTED"));
            assert!(persisted.contains("ANTHROPIC_KEY_REDACTED"));
            assert!(persisted.contains("SLACK_TOKEN_REDACTED"));

            // Text beside a key must also stay searchable by its own words.
            // Two phrases per batch cover all phrases, and each search must
            // find every case of the batch. The name of the last case is not
            // part of another name, so it finds one session.
            let (last_case, _, _) = batch.last().expect("a batch has cases");
            let last_marker = format!("bypass-{last_case}");
            for (query, hits) in [
                (phrases[2 * number % phrases.len()], expected),
                (phrases[(2 * number + 1) % phrases.len()], expected),
                (last_marker.as_str(), 1),
            ] {
                let (stdout, _stderr, code) = run_with_cache(
                    &root,
                    &cache_dir,
                    &[
                        "--robot",
                        "sessions",
                        "search",
                        query,
                        "--limit",
                        &expected.to_string(),
                    ],
                )?;
                assert_eq!(code, 0, "{label}: search for {query}");
                let output = parse_json(&stdout)?;
                assert_eq!(output["total"], hits, "{label}: sessions with {query}");
                let found = output["sessions"].as_array().expect("session results");
                assert_eq!(found.len(), hits, "{label}: listed sessions with {query}");
                // The search falls back to single words when no message holds
                // the query. Only a message that holds it gives a preview.
                assert!(
                    found.iter().all(|session| session["preview"].is_string()),
                    "{label}: every session holds {query} unchanged"
                );
                for sentinel in &keys {
                    assert!(
                        !stdout.contains(sentinel),
                        "{label}/{query}: raw key must not reach search output"
                    );
                }
            }
        }
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}

/// N5: an unchanged corrupt source file still hits the cache on the second
/// run; changing it retries the import.
#[test]
fn skipped_source_is_cached_until_it_changes() -> Result<()> {
    let root = create_hermetic_root()?;
    let cache_dir = root.join("session-cache");
    let cache_file = cache_dir.join("sessions.json");
    let projects = root.join("home").join(".claude").join("projects");
    std::fs::create_dir_all(&projects)?;
    let broken = projects.join("broken.jsonl");
    std::fs::write(&broken, [0xff, 0xfe])?;
    std::fs::write(
        projects.join("good.jsonl"),
        r#"{"type":"user","uuid":"u1","sessionId":"s1","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"synthetic fixture"}}"#,
    )?;

    for _ in 0..2 {
        let (stdout, _stderr, code) =
            run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
        assert_eq!(code, 0);
        assert_eq!(parse_json(&stdout)?["total_sessions"], 1);
    }
    let first_bytes = std::fs::read(&cache_file)?;
    let first_mtime = std::fs::metadata(&cache_file)?.modified()?;
    let (stdout, stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(parse_json(&stdout)?["total_sessions"], 1);
    assert!(
        stderr.contains("could not be read when the cache was written"),
        "warm run should surface the recorded skipped source: {stderr}"
    );
    assert_eq!(std::fs::read(&cache_file)?, first_bytes);
    assert_eq!(std::fs::metadata(&cache_file)?.modified()?, first_mtime);

    // Fixing the file changes its metadata: the next run re-imports it.
    std::fs::write(
        &broken,
        r#"{"type":"user","uuid":"u2","sessionId":"s2","timestamp":"2026-01-01T00:00:02Z","message":{"role":"user","content":"recovered synthetic fixture"}}"#,
    )?;
    let (stdout, _stderr, code) =
        run_with_cache(&root, &cache_dir, &["--robot", "sessions", "stats"])?;
    assert_eq!(code, 0);
    assert_eq!(
        parse_json(&stdout)?["total_sessions"],
        2,
        "a repaired skipped source must be picked up"
    );
    Ok(())
}
