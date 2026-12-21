use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn workspace_root() -> Result<PathBuf> {
    let mut current = std::env::current_dir()?;

    loop {
        let cargo_toml = current.join("Cargo.toml");
        if cargo_toml.exists() {
            let content = fs::read_to_string(&cargo_toml)?;
            if content.contains("[workspace]") {
                return Ok(current);
            }
        }

        if !current.pop() {
            break;
        }
    }

    Err(anyhow::anyhow!("could not locate workspace root"))
}

fn create_unique_test_root() -> Result<PathBuf> {
    let nonce = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system time before unix epoch")?
        .as_nanos();

    let root = std::env::temp_dir().join(format!(
        "terraphim-agent-hermetic-tests-{}-{}-{}",
        std::process::id(),
        ts,
        nonce
    ));

    fs::create_dir_all(&root)?;
    Ok(root)
}

/// Create a fresh, unique hermetic test root under `std::env::temp_dir()`.
/// Returns the root path so callers that need to read files written by the
/// spawned subprocess (e.g. `user_prompt_submit_tests` reading correction
/// files at `<root>/data/terraphim/learnings/`) can locate them. Refs #144.
pub fn create_hermetic_root() -> Result<PathBuf> {
    let root = create_unique_test_root()?;
    let data_dir = root.join("data");
    fs::create_dir_all(&data_dir)?;
    Ok(root)
}

#[allow(dead_code)]
pub fn apply_hermetic_env(cmd: &mut Command) -> Result<()> {
    let root = create_hermetic_root()?;
    set_hermetic_env(cmd, &root)
}

/// Apply the hermetic test environment rooted at `root` to `cmd`. Use this
/// when the caller needs to know the root path (e.g. to read files written
/// by the spawned subprocess). Refs #144.
#[allow(dead_code)]
pub fn set_hermetic_env(cmd: &mut Command, root: &Path) -> Result<()> {
    let role_config = workspace_root()?
        .join("crates/terraphim_agent/tests/fixtures/terraphim_engineer_config.json");
    set_hermetic_env_with_role_config(cmd, root, Some(&role_config))
}

/// Configure an isolated CLI profile with a specific bootstrap file, or built-in roles.
pub fn set_hermetic_env_with_role_config(
    cmd: &mut Command,
    root: &Path,
    role_config: Option<&Path>,
) -> Result<()> {
    let home_dir = root.join("home");
    let xdg_config_home = home_dir.join(".config");
    let terraphim_config_dir = xdg_config_home.join("terraphim");
    let data_dir = root.join("data");

    fs::create_dir_all(&home_dir)?;
    fs::create_dir_all(&terraphim_config_dir)?;
    fs::create_dir_all(&data_dir)?;

    // Write a per-test settings.toml that scopes ALL persistence to this
    // hermetic root, so no other process (other tests, ADF agents, a dev
    // REPL) shares its store or its role selection (ADR-3756 revision 2: the
    // plain-file store at `<data>/store`, the selection at `<data>/selection`).
    //
    // terraphim_settings uses `directories::ProjectDirs` to locate the
    // config dir, which differs by platform:
    //   - Linux:   $XDG_CONFIG_HOME/terraphim or $HOME/.config/terraphim
    //   - macOS:   $HOME/Library/Application Support/com.aks.terraphim
    //   - Windows: %APPDATA%/aks/terraphim/config
    // Write to all three under the hermetic HOME so whichever runs first
    // finds our settings.
    let store_dir = data_dir.join("store");
    let role_config_line = role_config
        .map(|path| format!("role_config = \"{}\"", path.display()))
        .unwrap_or_default();

    let settings_toml = format!(
        r#"
server_hostname = "127.0.0.1:8000"
api_endpoint = "http://localhost:8000/api"
initialized = "false"
default_data_path = "{data}"
{role_config_line}

[profiles.file]
type = "file"
root = "{store}"
"#,
        data = data_dir.display(),
        store = store_dir.display(),
    );
    let settings_dirs = [
        terraphim_config_dir.clone(),
        home_dir
            .join("Library")
            .join("Application Support")
            .join("com.aks.terraphim"),
    ];
    for dir in &settings_dirs {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("settings.toml"), &settings_toml)?;
    }

    let workspace = workspace_root()?;

    // No inherited TERRAPHIM_* variable reaches the child: the settings
    // take every one as an override, and some name host paths or a host
    // server (see `host_isolation.rs`). The ones the profile needs are set
    // here or by the caller afterwards.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TERRAPHIM_") {
            cmd.env_remove(key);
        }
    }
    cmd.current_dir(&workspace)
        .env("HOME", &home_dir)
        .env("XDG_CONFIG_HOME", &xdg_config_home)
        .env("TERRAPHIM_SETTINGS_PATH", &terraphim_config_dir)
        .env("TERRAPHIM_DEFAULT_DATA_PATH", &data_dir);
    // The CI runner units inherit the host's XDG data, cache and state
    // directories, and the startup update check is an HTTPS fetch (#608).
    // `host_isolation.rs` applies the same set for `isolated_command`.
    for (key, dir) in [
        ("XDG_DATA_HOME", "xdg-data"),
        ("XDG_CACHE_HOME", "xdg-cache"),
        ("XDG_STATE_HOME", "xdg-state"),
    ] {
        let path = root.join(dir);
        fs::create_dir_all(&path)?;
        cmd.env(key, path);
    }
    cmd.env("TERRAPHIM_SKIP_UPDATE_CHECK", "1");

    Ok(())
}
