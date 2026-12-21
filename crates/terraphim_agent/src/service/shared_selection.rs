//! The role selection `terraphim-agent` shares with every other Terraphim
//! process on the host, `terraphim_server` included (ADR-3756 revision 2,
//! terraphim-ai#3756 comment 134090).
//!
//! The selection lives in `<default_data_path>/selection`
//! ([`terraphim_persistence::selection`]), one record per field: the host's
//! selected role, and each project's choice keyed by the sha256 of the project
//! directory. Each field is replaced atomically on its own, so a change to
//! one never overwrites a concurrent change to another, and on one field the
//! last writer wins. The selection takes precedence over the role stored in
//! the persisted configuration.

use std::path::PathBuf;

use terraphim_persistence::selection::SelectionFile;
use terraphim_settings::DeviceSettings;

/// The selection directory for the settings that storage uses:
/// `TERRAPHIM_SETTINGS_PATH`, else the platform config directory, falling
/// back to the embedded defaults when no settings file can be read (as the
/// agent's configuration loading does).
pub(crate) fn dir() -> PathBuf {
    let settings_dir = std::env::var("TERRAPHIM_SETTINGS_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| DeviceSettings::default_config_path());
    let settings = DeviceSettings::load_from_env_and_file(Some(settings_dir))
        .unwrap_or_else(|_| DeviceSettings::default_embedded());
    terraphim_persistence::selection_dir(&settings)
}

fn file() -> SelectionFile {
    SelectionFile::new(dir())
}

/// The host's selected role, or `None` when no process has selected one.
pub(crate) fn role() -> anyhow::Result<Option<String>> {
    let file = file();
    file.role().map_err(|e| {
        anyhow::anyhow!(
            "cannot read the role selection in {}: {e}",
            file.path().display()
        )
    })
}

/// Selects `role` for the host.
pub(crate) fn set_role(role: &str) -> anyhow::Result<()> {
    let file = file();
    file.set_role(Some(role)).map_err(|e| {
        anyhow::anyhow!(
            "cannot write the role selection in {}: {e}",
            file.path().display()
        )
    })
}

/// The choice of the project with directory digest `digest`: `None` when it
/// has made none, `Some(None)` when it explicitly follows the host,
/// `Some(Some(role))` for a role.
pub(crate) fn project(digest: &str) -> anyhow::Result<Option<Option<String>>> {
    let file = file();
    file.project(digest).map_err(|e| {
        anyhow::anyhow!(
            "cannot read the project selection in {}: {e}",
            file.path().display()
        )
    })
}

/// Records the choice of the project with directory digest `digest`: a role,
/// or with `None` an explicit "follow the host".
pub(crate) fn set_project(digest: &str, role: Option<&str>) -> anyhow::Result<()> {
    let file = file();
    file.set_project(digest, role).map_err(|e| {
        anyhow::anyhow!(
            "cannot write the project selection in {}: {e}",
            file.path().display()
        )
    })
}
