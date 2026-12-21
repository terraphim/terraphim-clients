//! `isolated_command`: a `terraphim-agent` command cut off from the host
//! (#608). Kept apart from `cli_test_env.rs` so that test binaries which
//! include only this file use every item in it.

use std::path::Path;
use std::process::Command;

/// A `Command` for `program` that cannot read or write the host's
/// configuration or data and makes no update request: HOME and every XDG
/// base directory point under a fresh test root, and the startup update
/// check (an HTTPS fetch) is off. CI runner units inherit the host's XDG
/// directories, so they must be set explicitly. Settings the caller makes
/// afterwards with `.env(..)` win. `cli_test_env::set_hermetic_env` applies
/// the same set for the fuller hermetic profile.
pub fn isolated_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let root = tempfile::Builder::new()
        .prefix("terraphim-agent-isolated-")
        .tempdir()
        .expect("create isolated test root")
        .keep();
    let mut cmd = Command::new(program);
    point_under(&mut cmd, &root);
    cmd.env("TERRAPHIM_SKIP_UPDATE_CHECK", "1");
    cmd
}

fn point_under(cmd: &mut Command, root: &Path) {
    let home = root.join("home");
    for (key, path) in [
        ("HOME", home.clone()),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_DATA_HOME", root.join("xdg-data")),
        ("XDG_CACHE_HOME", root.join("xdg-cache")),
        ("XDG_STATE_HOME", root.join("xdg-state")),
    ] {
        std::fs::create_dir_all(&path).expect("create isolated directory");
        cmd.env(key, path);
    }
    // No inherited TERRAPHIM_* variable reaches the child. The settings take
    // every TERRAPHIM_* variable as an override (TERRAPHIM_DEFAULT_DATA_PATH
    // moves the data directory, and with it the shared selection), and
    // TERRAPHIM_SETTINGS_PATH, TERRAPHIM_DATA_PATH, TERRAPHIM_AGENDA_DB and
    // TERRAPHIM_SERVER name host paths or a host server directly (ADR-3756:
    // a host settings file may also name a 1.x sqlite or redb profile, now a
    // start-up error). The variables this helper and its callers need are
    // set below or afterwards.
    remove_inherited_terraphim_env(cmd);
    // The plain-file store has no locks (ADR-3756 revision 2), so isolated
    // children no longer need separate files to run in parallel. A settings
    // profile may still name `{instance}`, so the root's own name is given as
    // the instance, which replaces any inherited TERRAPHIM_INSTANCE and keeps
    // each isolated command's data apart.
    let instance = root
        .file_name()
        .and_then(|n| n.to_str())
        .expect("isolated root has a UTF-8 name");
    cmd.env("TERRAPHIM_INSTANCE", instance);
}

/// Removes from `cmd` every `TERRAPHIM_*` variable this process inherited.
fn remove_inherited_terraphim_env(cmd: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TERRAPHIM_") {
            cmd.env_remove(key);
        }
    }
}
