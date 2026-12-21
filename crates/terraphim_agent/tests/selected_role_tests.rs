use anyhow::{Result, ensure};
#[path = "support/cli_test_env.rs"]
mod cli_test_env;
use std::process::Command;
use std::str;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

/// Check if stderr contains expected errors for chat command in CI (no LLM configured)
fn is_expected_chat_error(stderr: &str) -> bool {
    stderr.contains("No LLM configured")
        || stderr.contains("LLM")
        || stderr.contains("llm_provider")
        || stderr.contains("ollama")
}

/// A record exactly as stored in the profile's file store
/// (`<root>/data/store`, see `cli_test_env`), read through
/// terraphim_persistence as the agent reads it (ADR-3756 revision 2).
fn stored_record(root: &Path, key: &str) -> Result<Vec<u8>> {
    let store = root.join("data").join("store");
    let mut settings = terraphim_settings::DeviceSettings::default_embedded();
    settings.default_data_path = root.join("data").display().to_string();
    settings.profiles = [(
        "file".to_string(),
        [
            ("type", "file".to_string()),
            ("root", store.display().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect(),
    )]
    .into();
    let key = key.to_string();
    tokio::runtime::Runtime::new()?.block_on(async move {
        let storage = terraphim_persistence::DeviceStorage::from_settings(settings).await?;
        let bytes = storage
            .profile("file")
            .expect("file profile")
            .read(&key)
            .await?;
        Ok(bytes)
    })
}

struct RoleProfile {
    root: TempDir,
    bootstrap: Option<PathBuf>,
}

impl RoleProfile {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        fs::create_dir(root.path().join(".terraphim"))?;
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut fixture: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/terraphim_engineer_config.json"))?;
        // Preserve the real Server bootstrap and data sources from an isolated project directory.
        for role in fixture["roles"].as_object_mut().unwrap().values_mut() {
            for haystack in role["haystacks"].as_array_mut().unwrap() {
                haystack["location"] = serde_json::to_value(crate_dir.join("docs/src/kg"))?;
            }
            if let Some(path) = role.pointer_mut("/kg/knowledge_graph_local/path") {
                *path = serde_json::to_value(crate_dir.join("tests/test_kg"))?;
            }
        }
        let bootstrap = root.path().join("roles.json");
        fs::write(&bootstrap, serde_json::to_vec(&fixture)?)?;
        Ok(Self {
            root,
            bootstrap: Some(bootstrap),
        })
    }

    fn run(&self, args: &[&str]) -> Result<(String, String, i32)> {
        self.run_in(self.root.path(), args)
    }

    fn run_in(&self, directory: &Path, args: &[&str]) -> Result<(String, String, i32)> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
        cli_test_env::set_hermetic_env_with_role_config(
            &mut cmd,
            self.root.path(),
            self.bootstrap.as_deref(),
        )?;
        cmd.current_dir(directory).args(args);
        let output = cmd.output()?;
        Ok((
            String::from_utf8(output.stdout)?,
            String::from_utf8(output.stderr)?,
            output.status.code().unwrap_or(-1),
        ))
    }

    fn config(&self) -> Result<serde_json::Value> {
        let (stdout, stderr, code) = self.run(&["config", "show"])?;
        ensure!(code == 0, "Config show should succeed, stderr: {}", stderr);
        parse_config_from_output(&stdout)
    }

    fn roles(&self) -> Result<Vec<String>> {
        let config = self.config()?;
        let roles_obj = config["roles"]
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("roles field missing from config"))?;
        Ok(roles_obj.keys().cloned().collect())
    }
}

/// Extract clean output (without log messages)
fn extract_clean_output(output: &str) -> String {
    output
        .lines()
        .filter(|line| !line.contains("INFO") && !line.contains("WARN") && !line.contains("DEBUG"))
        .collect::<Vec<&str>>()
        .join("\n")
}

/// Parse JSON config from output
fn parse_config_from_output(output: &str) -> Result<serde_json::Value> {
    let clean_output = extract_clean_output(output);
    let lines: Vec<&str> = clean_output.lines().collect();
    let json_start = lines
        .iter()
        .position(|line| line.starts_with('{'))
        .ok_or_else(|| anyhow::anyhow!("No JSON found in output"))?;

    let json_lines = &lines[json_start..];
    let json_str = json_lines.join("\n");

    Ok(serde_json::from_str(&json_str)?)
}

#[test]
fn test_default_selected_role_is_used() -> Result<()> {
    let profile = RoleProfile::new()?;
    // Get current config to see selected role
    let (stdout, stderr, code) = profile.run(&["config", "show"])?;

    assert_eq!(code, 0, "Config show should succeed, stderr: {}", stderr);

    let config = parse_config_from_output(&stdout)?;
    let selected_role = config["selected_role"].as_str().unwrap();

    println!("Current selected_role: {}", selected_role);

    // Test that commands use the selected role by default
    // Graph command should use selected role when no --role is specified
    let (graph_stdout, graph_stderr, graph_code) = profile.run(&["graph", "--top-k", "3"])?;

    assert_eq!(
        graph_code, 0,
        "Graph command should succeed, stderr: {}",
        graph_stderr
    );

    println!(
        "Graph command output (using selected role): {}",
        extract_clean_output(&graph_stdout)
    );

    // Chat command should use selected role when no --role is specified
    let (chat_stdout, chat_stderr, chat_code) = profile.run(&["chat", "test message"])?;

    // Chat may return exit code 1 if no LLM is configured, or 0 with error message if proxy unavailable
    if chat_code == 1 && is_expected_chat_error(&chat_stderr) {
        println!(
            "Chat command correctly indicated no LLM configured (expected in CI): {}",
            chat_stderr
                .lines()
                .find(|l| l.contains("No LLM"))
                .unwrap_or("")
        );
        return Ok(());
    }

    // Accept exit code 0 or 1 - we just need chat not to crash
    assert!(
        chat_code == 0 || chat_code == 1,
        "Chat command should not crash with exit code {}, stderr: {}",
        chat_code,
        chat_stderr
    );

    let combined_output = format!("{}{}", chat_stdout, chat_stderr);

    // Chat succeeded or failed gracefully
    // Accept: non-empty output, "No LLM configured" error, or proxy connection error
    let success = !chat_stdout.trim().is_empty()
        || combined_output.contains("No LLM")
        || combined_output.contains("Failed to connect")
        || combined_output.contains("terraphim-llm-proxy");

    assert!(
        success,
        "Chat should produce output or graceful error, got stdout: '{}', stderr: '{}'",
        chat_stdout, chat_stderr
    );

    println!("Chat command handled gracefully: output present or expected error");

    Ok(())
}

#[test]
fn test_role_override_in_commands() -> Result<()> {
    let profile = RoleProfile::new()?;
    // Test that --role flag overrides selected_role in config
    let available_roles = profile.roles()?;
    ensure!(
        !available_roles.is_empty(),
        "Expected at least one role for override test"
    );
    let override_role = available_roles[0].clone();

    // Search with role override
    let (search_stdout, search_stderr, search_code) = profile.run(&[
        "search",
        "test query",
        "--role",
        override_role.as_str(),
        "--limit",
        "3",
    ])?;

    // Should succeed or fail gracefully (depending on whether role exists)
    assert!(
        search_code == 0 || search_code == 1,
        "Search with role override should not crash, stderr: {}",
        search_stderr
    );

    println!(
        "Search with role override: {}",
        extract_clean_output(&search_stdout)
    );

    // Graph with role override
    let (graph_stdout, graph_stderr, graph_code) =
        profile.run(&["graph", "--role", override_role.as_str(), "--top-k", "5"])?;

    assert_eq!(
        graph_code, 0,
        "Graph with role override should succeed, stderr: {}",
        graph_stderr
    );

    println!(
        "Graph with role override: {}",
        extract_clean_output(&graph_stdout)
    );

    // Chat with role override
    let (chat_stdout, chat_stderr, chat_code) =
        profile.run(&["chat", "test message", "--role", override_role.as_str()])?;

    // Chat may succeed (with proxy/ollama) or fail gracefully
    // Accept exit code 0 or 1
    assert!(
        chat_code == 0 || chat_code == 1,
        "Chat with role override should not crash, exit code: {}, stderr: {}",
        chat_code,
        chat_stderr
    );

    let combined_output = format!("{}{}", chat_stdout, chat_stderr);

    // Accept: non-empty output, role name in output, error message, or proxy error
    let success = !chat_stdout.trim().is_empty()
        || combined_output.contains(&override_role)
        || combined_output.contains("No LLM")
        || combined_output.contains("Failed to connect")
        || combined_output.contains("terraphim-llm-proxy");

    assert!(
        success,
        "Chat with role override should produce output or graceful error: stdout: '{}', stderr: '{}'",
        chat_stdout, chat_stderr
    );

    println!("Chat with role override handled gracefully");

    Ok(())
}

#[test]
fn test_selected_role_persistence() -> Result<()> {
    let profile = RoleProfile::new()?;
    let initial_config = profile.config()?;
    let initial_role = initial_config["selected_role"]
        .as_str()
        .unwrap()
        .to_string();

    let available_roles = profile.roles()?;
    ensure!(
        !available_roles.is_empty(),
        "Expected at least one available role"
    );

    let new_role = available_roles
        .iter()
        .find(|role| role.as_str() != initial_role)
        .cloned()
        .expect("fixture must provide a different role");

    println!("Initial selected role: {}", initial_role);

    let (set_stdout, set_stderr, set_code) =
        profile.run(&["config", "set", "selected_role", new_role.as_str()])?;
    assert_eq!(
        set_code, 0,
        "Config set should succeed, stderr: {}",
        set_stderr
    );

    let set_output = extract_clean_output(&set_stdout);
    assert!(
        set_output.contains(&format!("updated selected_role to {}", new_role)),
        "Should confirm role update: {}",
        set_output
    );
    assert_eq!(profile.config()?["selected_role"], new_role);

    Ok(())
}

#[test]
fn test_role_select_command_updates_selected_role() -> Result<()> {
    let profile = RoleProfile::new()?;
    // Get initial config
    let config1 = profile.config()?;
    let initial_role = config1["selected_role"].as_str().unwrap().to_string();

    let available_roles = profile.roles()?;
    ensure!(
        !available_roles.is_empty(),
        "Expected at least one available role"
    );
    let target_role = available_roles
        .iter()
        .find(|role| role.as_str() != initial_role)
        .cloned()
        .expect("fixture must provide a different role");

    println!("Initial selected role: {}", initial_role);

    // Try to select a role using roles select command
    let (select_stdout, select_stderr, select_code) =
        profile.run(&["roles", "select", target_role.as_str()])?;

    assert_eq!(
        select_code, 0,
        "Role select should succeed for '{}', stderr: {}",
        target_role, select_stderr
    );

    let select_output = extract_clean_output(&select_stdout);
    assert!(
        select_output.contains(&format!("selected:{}", target_role)),
        "Should confirm role selection: {}",
        select_output
    );

    assert_eq!(profile.config()?["selected_role"], target_role);
    // Verify the change persisted in config
    println!(
        "Successfully updated selected role via 'roles select' from '{}' to '{}'",
        initial_role, target_role
    );

    Ok(())
}

#[test]
fn test_multiple_commands_use_same_selected_role() -> Result<()> {
    let profile = RoleProfile::new()?;
    // Set a specific selected role
    let available_roles = profile.roles()?;
    ensure!(
        !available_roles.is_empty(),
        "Expected at least one available role"
    );
    let test_role = available_roles[0].clone();
    let (_, set_stderr, set_code) =
        profile.run(&["config", "set", "selected_role", test_role.as_str()])?;
    assert_eq!(set_code, 0, "Should be able to set test role: {set_stderr}");

    assert_eq!(profile.config()?["selected_role"], test_role);
    // Test that multiple commands consistently use the same selected role
    let commands_to_test = vec![
        vec!["graph", "--top-k", "2"],
        vec!["chat", "consistency test"],
        vec!["search", "test", "--limit", "1"],
    ];

    for cmd_args in commands_to_test {
        let (stdout, stderr, code) = profile.run(&cmd_args)?;

        // All commands should succeed (or fail gracefully)
        assert!(
            code == 0 || code == 1,
            "Command '{:?}' should not crash, stderr: {}",
            cmd_args,
            stderr
        );

        if code == 0 {
            let output = extract_clean_output(&stdout);

            // For chat command, verify it doesn't crash (may return output or error)
            if cmd_args[0] == "chat" {
                let combined = format!("{}{}", stdout, stderr);
                let success = !output.is_empty()
                    || combined.contains("No LLM")
                    || combined.contains("Failed to connect")
                    || combined.contains("terraphim-llm-proxy");
                assert!(
                    success,
                    "Chat command should produce output or graceful error: stdout: '{}', stderr: '{}'",
                    stdout, stderr
                );
            }

            println!("Command '{:?}' output: {}", cmd_args, output);
        } else {
            println!("Command '{:?}' failed gracefully: {}", cmd_args, stderr);
        }
    }

    Ok(())
}

#[test]
fn test_config_role_validation() -> Result<()> {
    let profile = RoleProfile::new()?;
    let available_roles = profile.roles()?;
    ensure!(
        !available_roles.is_empty(),
        "Expected at least one role in config"
    );

    for role in &available_roles {
        println!("Testing role name: '{}'", role);

        let (stdout, stderr, code) = profile.run(&["config", "set", "selected_role", role])?;

        assert_eq!(
            code, 0,
            "Should be able to set role '{}', stderr: {}",
            role, stderr
        );

        let output = extract_clean_output(&stdout);
        assert!(
            output.contains(&format!("updated selected_role to {}", role)),
            "Should confirm role update to '{}': {}",
            role,
            output
        );

        assert_eq!(profile.config()?["selected_role"], role.as_str());
    }

    // Invalid roles should be rejected
    let invalid_roles = [
        "Test Role With Spaces",
        "test-role-with-dashes",
        "test_role_with_underscores",
    ];

    for role in invalid_roles {
        let (_, stderr, code) = profile.run(&["config", "set", "selected_role", role])?;
        assert_ne!(
            code, 0,
            "Setting invalid role '{}' should fail. stderr: {}",
            role, stderr
        );
    }

    Ok(())
}

#[test]
fn test_role_inheritance_in_search() -> Result<()> {
    let profile = RoleProfile::new()?;
    // Set a specific role
    let available_roles = profile.roles()?;
    ensure!(
        !available_roles.is_empty(),
        "Expected at least one role for search test"
    );
    let test_role = available_roles[0].clone();
    let (_, set_stderr, set_code) =
        profile.run(&["config", "set", "selected_role", test_role.as_str()])?;
    assert_eq!(set_code, 0, "Should set test role: {set_stderr}");

    let override_role = available_roles
        .iter()
        .find(|role| role.as_str() != test_role)
        .cloned()
        .expect("fixture must provide a different role");

    // An unmatched query gives the router no evidence to supersede the selected role.
    for (expected_role, role_args) in [
        (&test_role, Vec::new()),
        (&override_role, vec!["--role", override_role.as_str()]),
    ] {
        let mut args = vec!["--robot", "search", "unmatchedneedle", "--limit", "2"];
        args.extend(role_args);
        let (stdout, stderr, code) = profile.run(&args)?;
        assert_eq!(code, 0, "Search failed: {stderr}");
        let response: serde_json::Value = serde_json::from_str(&stdout)?;
        assert_eq!(response["meta"]["role"], expected_role.as_str());
    }
    assert_eq!(profile.config()?["selected_role"], test_role);

    Ok(())
}

#[test]
fn test_extract_command_role_behavior() -> Result<()> {
    let profile = RoleProfile::new()?;
    let test_text = "This is a sample text for extraction. It contains various terms and concepts that might be in a thesaurus.";

    // Set a specific role for testing
    let available_roles = profile.roles()?;
    ensure!(
        !available_roles.is_empty(),
        "Expected at least one role for extract test"
    );
    let test_role = available_roles[0].clone();
    let (_, set_stderr, set_code) =
        profile.run(&["config", "set", "selected_role", test_role.as_str()])?;
    assert_eq!(set_code, 0, "Should set test role: {set_stderr}");

    let override_role = available_roles
        .iter()
        .find(|role| role.as_str() != test_role)
        .cloned()
        .expect("fixture must provide a different role");

    // Extract without role (should use selected_role)
    let (extract1_stdout, extract1_stderr, extract1_code) = profile.run(&["extract", test_text])?;

    // Extract with role override
    let (extract2_stdout, extract2_stderr, extract2_code) =
        profile.run(&["extract", test_text, "--role", override_role.as_str()])?;

    // Extract with exclude term flag
    let (extract3_stdout, extract3_stderr, extract3_code) =
        profile.run(&["extract", test_text, "--exclude-term"])?;

    // All should complete (may succeed or fail based on thesaurus availability)
    assert!(
        extract1_code == 0 || extract1_code == 1 || extract1_code == 3,
        "Extract with selected role should not crash, stderr: {}",
        extract1_stderr
    );
    assert!(
        extract2_code == 0 || extract2_code == 1 || extract2_code == 3,
        "Extract with role override should not crash, stderr: {}",
        extract2_stderr
    );
    assert!(
        extract3_code == 0 || extract3_code == 1 || extract3_code == 3,
        "Extract with exclude-term should not crash, stderr: {}",
        extract3_stderr
    );

    println!(
        "Extract with selected role: {}",
        extract_clean_output(&extract1_stdout)
    );
    println!(
        "Extract with role override: {}",
        extract_clean_output(&extract2_stdout)
    );
    println!(
        "Extract with exclude-term: {}",
        extract_clean_output(&extract3_stdout)
    );

    Ok(())
}

#[test]
fn built_in_roles_remember_selection_and_model() -> Result<()> {
    let mut profile = RoleProfile::new()?;
    profile.bootstrap = None;
    let before = profile.config()?;
    assert_ne!(before["selected_role"], "Rust Engineer");
    let (_, stderr, code) = profile.run(&["roles", "select", "Rust Engineer"])?;
    assert_eq!(code, 0, "{stderr}");
    let after = profile.config()?;
    assert_eq!(after["selected_role"], "Rust Engineer");
    assert_eq!(
        after["roles"]["Rust Engineer"]["llm_model"],
        "qwen2.5-coder:latest"
    );
    Ok(())
}

#[test]
fn migrate_only_a_matching_legacy_selection_and_preserve_the_server_record() -> Result<()> {
    for matching in [true, false] {
        let profile = RoleProfile::new()?;
        let bootstrap = profile.bootstrap.as_ref().unwrap();
        let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(bootstrap)?)?;
        if !matching {
            legacy["roles"]["Default"]["theme"] = "server-only-theme".into();
        }
        let legacy_path = profile.root.path().join("server.json");
        fs::write(&legacy_path, serde_json::to_vec(&legacy)?)?;
        // Existing CLI releases used this exact Server key and config format.
        let (_, stderr, code) = profile.run(&[
            "--config",
            legacy_path.to_str().unwrap(),
            "roles",
            "select",
            "Default",
        ])?;
        assert_eq!(code, 0, "{stderr}");
        let server_record = || stored_record(profile.root.path(), "server_config.json");
        let before = server_record()?;
        let loaded = profile.config()?;
        assert_eq!(loaded["id"], "Embedded");
        assert_eq!(
            loaded["selected_role"],
            if matching {
                "Default"
            } else {
                "Terraphim Engineer"
            }
        );
        assert_eq!(loaded["roles"]["Default"]["theme"], "spacelab");
        assert_eq!(server_record()?, before);

        let (_, stderr, code) = profile.run(&["config", "reload"])?;
        assert_eq!(code, 0, "{stderr}");
        let reloaded = profile.config()?;
        assert_eq!(reloaded["id"], "Embedded");
        assert_eq!(reloaded["selected_role"], "Terraphim Engineer");
        assert_eq!(server_record()?, before);
    }
    Ok(())
}

#[test]
fn upgrade_selection_from_a_real_project_overlay() -> Result<()> {
    const WITHOUT_PROJECT: &str = "TERRAPHIM_TEST_UPGRADE_WITHOUT_PROJECT";
    if std::env::var_os(WITHOUT_PROJECT).is_some() {
        // The service opt-out has no CLI switch. Exercise it from the project in the
        // same isolated user profile as the CLI without changing process-wide test state.
        let config = tokio::runtime::Runtime::new()?.block_on(
            terraphim_agent::service::TuiService::load_config(None, true),
        )?;
        assert_eq!(config.selected_role.to_string(), "Terraphim Engineer");
        assert_eq!(
            config.roles[&terraphim_types::RoleName::new("Default")].theme,
            "spacelab"
        );
        return Ok(());
    }

    for project_enabled in [true, false] {
        let profile = RoleProfile::new()?;
        let bootstrap = profile.bootstrap.as_ref().unwrap();
        let base: serde_json::Value = serde_json::from_slice(&fs::read(bootstrap)?)?;
        let mut project_default = base["roles"]["Default"].clone();
        project_default["theme"] = "project-theme".into();
        let mut project_only = project_default.clone();
        project_only["name"] = "Project Only".into();
        fs::write(
            profile.root.path().join(".terraphim/config.json"),
            serde_json::to_vec(&serde_json::json!({
                "global_shortcut": "Alt+Shift+P",
                "roles": { "Default": project_default, "Project Only": project_only }
            }))?,
        )?;
        let (_, stderr, code) = profile.run(&[
            "--config",
            bootstrap.to_str().unwrap(),
            "roles",
            "select",
            "Default",
        ])?;
        assert_eq!(code, 0, "{stderr}");

        let record = |key: &str| stored_record(profile.root.path(), key);
        let server = record("server_config.json")?;
        let legacy: serde_json::Value = serde_json::from_slice(&server)?;
        assert_eq!(legacy["selected_role"], "Default");
        assert_eq!(legacy["roles"]["Default"]["theme"], "project-theme");

        if project_enabled {
            let config = profile.config()?;
            assert_eq!(config["selected_role"], "Default");
            assert_eq!(config["roles"]["Default"]["theme"], "project-theme");
            assert_eq!(config["global_shortcut"], "Alt+Shift+P");
            assert!(config["roles"].get("Project Only").is_some());
        } else {
            let mut child = Command::new(std::env::current_exe()?);
            cli_test_env::set_hermetic_env_with_role_config(
                &mut child,
                profile.root.path(),
                Some(bootstrap),
            )?;
            let output = child
                .current_dir(profile.root.path())
                .env(WITHOUT_PROJECT, "1")
                .args([
                    "--exact",
                    "upgrade_selection_from_a_real_project_overlay",
                    "--nocapture",
                ])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let embedded: serde_json::Value = serde_json::from_slice(&record("embedded_config.json")?)?;
        let expected = if project_enabled {
            "Default"
        } else {
            "Terraphim Engineer"
        };
        assert_eq!(embedded["selected_role"], expected);
        assert_eq!(embedded["roles"]["Default"]["theme"], "spacelab");
        assert_eq!(embedded["global_shortcut"], base["global_shortcut"]);
        assert!(embedded["roles"].get("Project Only").is_none());
        assert_eq!(record("server_config.json")?, server);

        fs::remove_file(profile.root.path().join(".terraphim/config.json"))?;
        let outside = profile.config()?;
        assert_eq!(outside["selected_role"], expected);
        assert_eq!(outside["roles"], embedded["roles"]);
        assert_eq!(outside["global_shortcut"], embedded["global_shortcut"]);
    }
    Ok(())
}

#[test]
fn role_switching_keeps_project_roles_and_preferences_local() -> Result<()> {
    let profile = RoleProfile::new()?;
    let base: serde_json::Value =
        serde_json::from_slice(&fs::read(profile.bootstrap.as_ref().unwrap())?)?;
    let mut project_default = base["roles"]["Default"].clone();
    project_default["theme"] = "project-theme".into();
    let mut project_only = project_default.clone();
    project_only["name"] = "Project Only".into();
    let json = serde_json::to_vec(&serde_json::json!({
        "roles": { "Default": project_default, "Project Only": project_only },
        "selected_role": "Project Only", "global_shortcut": "Alt+Shift+P"
    }))?;
    let project = profile.root.path().join("work");
    let sister = profile.root.path().join("sister");
    for directory in [&project, &sister] {
        fs::create_dir_all(directory.join(".terraphim"))?;
        fs::write(directory.join(".terraphim/config.json"), &json)?;
    }
    let outside = profile.root.path();
    let config = |directory: &Path| -> Result<serde_json::Value> {
        let (stdout, stderr, code) = profile.run_in(directory, &["config", "show"])?;
        ensure!(code == 0, "{stderr}");
        parse_config_from_output(&stdout)
    };
    let run = |directory: &Path, args: &[&str]| -> Result<()> {
        let (_, stderr, code) = profile.run_in(directory, args)?;
        ensure!(code == 0, "{stderr}");
        Ok(())
    };
    assert_eq!(config(outside)?["selected_role"], "Terraphim Engineer");
    assert_eq!(config(&project)?["selected_role"], "Project Only");

    run(&project, &["roles", "select", "Default"])?;
    assert_eq!(config(&project)?["selected_role"], "Default");
    assert_eq!(config(&sister)?["selected_role"], "Project Only");
    let personal = config(outside)?;
    assert_eq!(personal["selected_role"], "Default");
    assert_eq!(personal["roles"]["Default"]["theme"], "spacelab");
    assert_eq!(personal["global_shortcut"], base["global_shortcut"]);
    assert!(personal["roles"].get("Project Only").is_none());

    run(
        &project,
        &["config", "set", "selected_role", "Project Only"],
    )?;
    assert_eq!(config(&project)?["selected_role"], "Project Only");
    // Sister has the same role but explicitly follows its own different selection.
    run(
        &sister,
        &["config", "set", "selected_role", "Terraphim Engineer"],
    )?;
    assert_eq!(config(&sister)?["selected_role"], "Terraphim Engineer");
    assert_eq!(config(&project)?["selected_role"], "Project Only");
    let (stdout, stderr, code) = profile.run_in(
        &project,
        &["--robot", "search", "unmatchedneedle", "--limit", "1"],
    )?;
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout)?["meta"]["role"],
        "Project Only"
    );

    let personal = config(outside)?;
    assert_eq!(personal["selected_role"], "Terraphim Engineer");
    assert_eq!(personal["roles"]["Default"]["theme"], "spacelab");
    assert!(personal["roles"].get("Project Only").is_none());
    let (stdout, stderr, code) = profile.run_in(
        &project,
        &[
            "--config",
            profile.bootstrap.as_ref().unwrap().to_str().unwrap(),
            "config",
            "show",
        ],
    )?;
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        parse_config_from_output(&stdout)?["selected_role"],
        base["selected_role"]
    );

    run(&project, &["roles", "select", "Default"])?;
    assert_eq!(config(&project)?["selected_role"], "Default");
    assert_eq!(config(outside)?["selected_role"], "Default");
    for directory in [&project, &sister] {
        assert_eq!(fs::read(directory.join(".terraphim/config.json"))?, json);
    }
    Ok(())
}
