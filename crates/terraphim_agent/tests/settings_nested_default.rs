//! #610: a nested default in settings.toml loads correctly.
//!
//! terraphim_settings 1.20.2 passed settings.toml through shellexpand, which
//! ends a `${VAR:-default}` default at the first `}`, so
//! `${TERRAPHIM_DATA_PATH:-${HOME}/.terraphim}` loaded as the literal
//! `${HOME/.terraphim}` (seen in CI job 98318). 1.20.5 resolves nested
//! defaults first (terraphim-config-persistence #28).
//!
//! The real binary loads a hermetic settings.toml whose `default_data_path`
//! is that nested form, with `TERRAPHIM_DATA_PATH` unset and `HOME` set for
//! the child only, and the test reads the loaded value from the agent's own
//! log line `Loaded settings: DeviceSettings { ... }`.

mod support;

use std::fs;
use std::process::Command;

use support::binary::agent_binary;
use support::cli_test_env::{create_hermetic_root, set_hermetic_env};

#[test]
fn a_nested_default_data_path_loads_with_home_expanded() {
    let root = create_hermetic_root().expect("hermetic root");
    let mut cmd = Command::new(agent_binary());
    cmd.args(["roles", "list"]);
    set_hermetic_env(&mut cmd, &root).expect("hermetic env");

    // Point default_data_path at the nested form in every settings.toml the
    // hermetic profile wrote (Linux and macOS lookup locations).
    let home = root.join("home");
    let mut rewritten = 0;
    for dir in [
        home.join(".config/terraphim"),
        home.join("Library/Application Support/com.aks.terraphim"),
    ] {
        let path = dir.join("settings.toml");
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let text: String = text
            .lines()
            .map(|line| {
                if line.starts_with("default_data_path") {
                    r#"default_data_path = "${TERRAPHIM_DATA_PATH:-${HOME}/.terraphim}""#
                        .to_string()
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&path, text).expect("rewrite settings.toml");
        rewritten += 1;
    }
    assert!(rewritten > 0, "the hermetic profile wrote no settings.toml");

    let output = cmd
        .env_remove("TERRAPHIM_DATA_PATH")
        // The hermetic profile sets this; as a TERRAPHIM_ env layer it would
        // override default_data_path and hide what settings.toml loads as.
        .env_remove("TERRAPHIM_DEFAULT_DATA_PATH")
        .env("RUST_LOG", "info")
        .output()
        .expect("run terraphim-agent");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "roles list failed: {:?}\n{stderr}",
        output.status
    );

    let expected = format!("default_data_path: \"{}/.terraphim\"", home.display());
    let loaded: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("Loaded settings: DeviceSettings"))
        .collect();
    assert!(
        !loaded.is_empty(),
        "the agent logged no loaded settings, so the value is unproven:\n{stderr}"
    );
    for line in loaded {
        assert!(
            line.contains(&expected),
            "nested default not resolved; expected `{expected}` in:\n{line}"
        );
    }
}
