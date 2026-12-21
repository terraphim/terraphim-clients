//! This integration test has its own process so it can isolate the working directory
//! used for relative project configuration discovery.
use std::path::Path;

use terraphim_mcp::server::startup::{self, ConfigProfile};

#[test]
fn resolve_config_falls_back_to_profile_without_usable_project_config() {
    let sandbox = tempfile::tempdir().unwrap();
    let ancestor_config = sandbox.path().join(".terraphim");
    std::fs::create_dir(&ancestor_config).unwrap();
    std::fs::write(ancestor_config.join("role-broken.json"), "{ not json").unwrap();

    let work = sandbox.path().join("workspace");
    std::fs::create_dir_all(work.join("empty")).unwrap();
    std::fs::create_dir_all(work.join("no_roles/.terraphim")).unwrap();
    let original_dir = std::env::current_dir().unwrap();
    std::env::set_current_dir(&work).unwrap();

    // Relative discovery ends at this workspace even when TMPDIR is inside
    // a configured project. Keep the explicitly empty, missing and roleless
    // sources distinct.
    let paths = ["empty", "no_roles", "empty/does-not-exist"];
    let configs =
        paths.map(|dir| startup::resolve_config(ConfigProfile::Server, Some(Path::new(dir))));
    std::env::set_current_dir(original_dir).unwrap();

    let expected = startup::profile_config(ConfigProfile::Server);
    for (dir, config) in paths.into_iter().zip(configs) {
        let config = config.unwrap();
        assert_eq!(config.selected_role, expected.selected_role, "{dir}");
        assert_eq!(config.roles.len(), expected.roles.len(), "{dir}");
    }
}
