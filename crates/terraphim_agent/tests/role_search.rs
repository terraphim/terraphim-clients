//! Real offline role retrieval with the knowledge graph outside the haystack.
#[path = "support/cli_test_env.rs"]
mod cli_test_env;
use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn alias_search_returns_the_source_before_applying_limit() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let kg = root.join("kg");
    let notes = root.join("notes");
    fs::create_dir(&kg)?;
    fs::create_dir(&notes)?;
    fs::write(
        kg.join("alternative.md"),
        "# Alternative\n\nsynonyms:: план б, other option\n",
    )?;
    let sentence = "Choose an alternative before departure.";
    fs::write(
        notes.join("source.md"),
        format!("# Journey\n\n{}\n{sentence}\n", "é".repeat(2500)),
    )?;
    fs::write(notes.join("other.md"), "# Alternatives\n\nплан Б\n")?;
    let amendment = "| Amendment, 12 April | D72, revision 4. Entry closed. |";
    for i in 0..35 {
        fs::write(
            notes.join(format!("draft{i}.md")),
            "D72 revision 1. D72 draft. D72 draft.",
        )?;
    }
    fs::write(
        notes.join("latest.md"),
        format!("{amendment}\nThe amendment stands. Read D72 revision 4."),
    )?;
    let cfg = root.join("role.json");
    fs::write(&cfg,json!({
        "id":"Embedded", "default_role":"Travel","selected_role":"Travel",
        "roles":{"Travel":{
            "name":"Travel","shortname":"travel","relevance_function":"terraphim-graph","theme":"lumen","terraphim_it":false,
            "haystacks":[{"location":notes,"read_only":true,"service":"Ripgrep"}],
            "kg":{"automata_path":null,"knowledge_graph_local":{"input_type":"markdown","path":kg},"public":false,"publish":false}
        }}
    }).to_string())?;
    for query in [
        "ПЛАН Б",
        "план Б",
        "other option",
        "alternative",
        "unrelated ballast",
        "D72",
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
        cli_test_env::set_hermetic_env_with_role_config(&mut cmd, root, Some(&cfg))?;
        let output = cmd
            .current_dir(root)
            .arg("--config")
            .arg(&cfg)
            .args([
                "--robot", "--format", "json", "search", query, "--role", "Travel", "--limit", "1",
                "--fields", "full",
            ])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let response: Value = serde_json::from_slice(&output.stdout)?;
        let data = &response["data"];
        if query == "unrelated ballast" {
            assert_eq!(data["results"], json!([]));
        } else if query == "D72" {
            assert_eq!(data["total_matches"], 1, "{data}");
            assert_eq!(data["results"][0]["preview"], amendment, "{data}");
        } else {
            assert_eq!(data["wildcard_fallback"], false, "{query}: {data}");
            assert_eq!(data["total_matches"], 1, "{query}: {data}");
            assert_eq!(data["results"][0]["preview"], sentence, "{query}: {data}");
        }
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    cli_test_env::set_hermetic_env_with_role_config(&mut cmd, root, Some(&cfg))?;
    let output = cmd
        .current_dir(root)
        .arg("--config")
        .arg(&cfg)
        .args([
            "replace",
            "ПЛАН Б",
            "--role",
            "Travel",
            "--boundary",
            "word",
        ])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout)?.trim().to_lowercase(),
        "alternative"
    );
    Ok(())
}
