//! Shared helpers for mcp_server integration-test binaries.
//!
//! Each integration-test binary compiles its own copy of this module, so some
//! helpers are unused in any given binary — that is inherent to shared test
//! support, not dead code. (File-level allow is scoped to test infrastructure.)
#![allow(dead_code)]
//! Test support for `terraphim_mcp_server` integration tests.
//!
//! Provides a hermetic test root + `apply_hermetic_env` so stdio-driven tests
//! can spawn the real `terraphim_mcp_server` binary without depending on a
//! sibling `terraphim_settings/` repository, the host's `.terraphim/` config
//! or the host's `~/.config/terraphim/settings.toml`. Refs #143, #604.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

// Each integration-test binary compiles its own copy of this module, so the
// helpers below can appear "unused" when only some of them are referenced by a
// particular test target. Suppress the noise rather than gating on a feature
// flag we do not need.
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn create_unique_test_root() -> Result<PathBuf> {
    let nonce = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system time before unix epoch")?
        .as_nanos();

    let root = std::env::temp_dir().join(format!(
        "terraphim-mcp-server-hermetic-tests-{}-{}-{}",
        std::process::id(),
        ts,
        nonce
    ));

    fs::create_dir_all(&root)?;
    Ok(root)
}

/// Resolve the path to the terraphim_mcp_server binary.
///
/// Priority:
/// 1. `TERRAPHIM_MCP_SERVER_BIN` environment variable (CI/build-runner override)
/// 2. `CARGO_BIN_EXE_terraphim_mcp_server`, which Cargo sets for this package's
///    integration tests and guarantees is built first. Unlike a
///    `../../target/debug` guess this holds under any `CARGO_TARGET_DIR`.
pub fn mcp_server_binary() -> anyhow::Result<std::path::PathBuf> {
    if let Ok(bin) = std::env::var("TERRAPHIM_MCP_SERVER_BIN") {
        let path = std::path::PathBuf::from(bin);
        if path.exists() {
            return Ok(path);
        }
    }

    let path = std::path::PathBuf::from(env!("CARGO_BIN_EXE_terraphim_mcp_server"));
    if path.exists() {
        return Ok(path);
    }

    anyhow::bail!(
        "terraphim_mcp_server binary not found at {}. Set TERRAPHIM_MCP_SERVER_BIN or run: cargo build -p terraphim_mcp_server",
        path.display()
    )
}

/// Create a fresh, unique hermetic test root under `std::env::temp_dir()`.
/// Tests should `cmd.current_dir(&root)` so `terraphim_config::project::discover()`
/// does not walk up to a host `.terraphim/` directory. Refs #143.
pub fn create_hermetic_root() -> Result<PathBuf> {
    create_unique_test_root()
}

/// Point every settings, config and data lookup of a spawned server at
/// directories under `root`, so it never reads or writes the host's.
///
/// The loader chain reads:
/// - `HOME`, and the XDG base directories through `directories::ProjectDirs`
///   (`terraphim_settings::DeviceSettings::default_config_path` for
///   `settings.toml`, `default_embedded` for the data dir);
/// - `TERRAPHIM_SETTINGS_PATH` (`terraphim_persistence`);
/// - every `TERRAPHIM_*` variable, as an override layer on the settings
///   (`DeviceSettings::load_from_env_and_file`). CI exports some of these
///   (for example `TERRAPHIM_SERVER_BIN`), so inherited ones are removed;
/// - the storage profiles in that `settings.toml`, which this helper writes
///   with every path under `root` (the embedded default uses `/tmp`).
///
/// The rest of the environment is kept on purpose: `PATH`, and
/// `LLVM_PROFILE_FILE`, which `cargo llvm-cov` sets so the instrumented server
/// writes its coverage profile where the report can find it.
///
/// Tokio tests can pass `command.as_std_mut()`. Refs #604.
pub fn apply_hermetic_env(command: &mut Command, root: &Path) -> Result<()> {
    let home = root.join("home");
    let config = root.join("xdg-config");
    let data = root.join("xdg-data");
    let cache = root.join("xdg-cache");
    let state = root.join("xdg-state");
    for dir in [&home, &config, &data, &cache, &state] {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TERRAPHIM_") {
            command.env_remove(&key);
        }
    }
    // Without a settings.toml, terraphim_settings writes its embedded
    // default, whose data path is shared by every process on the host. Write one whose data and every profile live under
    // `root`, where each platform's settings lookup finds it: Linux uses
    // $XDG_CONFIG_HOME/terraphim (also TERRAPHIM_SETTINGS_PATH, read by
    // terraphim_persistence); macOS uses ProjectDirs under $HOME.
    let settings = format!(
        r#"server_hostname = "127.0.0.1:8000"
api_endpoint = "http://localhost:8000/api"
initialized = "false"
default_data_path = "{data}"

[profiles.file]
type = "file"
root = "{store}"
"#,
        data = root.join("data").display(),
        store = root.join("data").join("store").display(),
    );
    for dir in [
        config.join("terraphim"),
        home.join("Library/Application Support/com.aks.terraphim"),
    ] {
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        fs::write(dir.join("settings.toml"), &settings)
            .with_context(|| format!("write settings in {}", dir.display()))?;
    }
    command
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CACHE_HOME", &cache)
        .env("XDG_STATE_HOME", &state)
        .env("TERRAPHIM_SETTINGS_PATH", config.join("terraphim"));
    Ok(())
}

/// Read a child's stderr to the end on a background thread, so its pipe can
/// never fill and block the child. Each line is forwarded to this test's own
/// stderr as it arrives (nextest keeps it, and prints it if the test is killed
/// for hanging); the joined handle returns the whole text. Refs #604.
pub fn drain_stderr(stderr: impl Read + Send + 'static) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut text = String::new();
        for line in BufReader::new(stderr)
            .lines()
            .map_while(std::result::Result::ok)
        {
            eprintln!("[server stderr] {line}");
            text.push_str(&line);
            text.push('\n');
        }
        text
    })
}
