//! Command definitions are markdown files with YAML front matter. The YAML
//! moved from serde_yaml 0.9 to terraphim_yaml (terraphim-ai#3699); these
//! tests read real files.
#![cfg(feature = "repl-custom")]

use std::path::{Path, PathBuf};

use terraphim_agent::commands::markdown_parser::MarkdownCommandParser;
use terraphim_agent::commands::{CommandDefinition, ExecutionMode, RiskLevel};

fn front_matter(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(front, _)| front)
        .expect("front matter")
}

fn shipped_command_files() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("commands");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .filter(|p| p.file_name().is_some_and(|n| n != "README.md"))
        .collect();
    files.sort();
    files
}

/// The front matter of every shipped command file is YAML that reads, writes
/// and reads back as the same value.
#[test]
fn shipped_command_front_matter_round_trips() {
    let files = shipped_command_files();
    assert_eq!(files.len(), 6, "{files:?}");
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        let value: terraphim_yaml::Value = terraphim_yaml::from_str(front_matter(&text))
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(value["name"].as_str().is_some(), "{}", path.display());
        let written = terraphim_yaml::to_string(&value).unwrap();
        let back: terraphim_yaml::Value = terraphim_yaml::from_str(&written).unwrap();
        assert_eq!(back, value, "{}", path.display());
    }
}

/// A command file written to disk parses through the command parser, and its
/// definition writes and reads back unchanged. The values are the ones that
/// YAML 1.1 readers turn into booleans or octal numbers.
#[tokio::test]
async fn a_command_file_parses_and_its_definition_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("yaml-words.md");
    std::fs::write(
        &path,
        r#"---
name: yaml-words
description: "Words YAML 1.1 reads as booleans: yes, no, on, off"
usage: "yaml-words [mode]"
category: Testing
version: "0755"
risk_level: medium
execution_mode: hybrid
permissions:
  - read
  - yes
aliases: [on, off, y, n, 0o17]
parameters:
  - name: mode
    type: string
    required: false
    allowed_values: [yes, no, "true", ~x]
    default_value: yes
    description: "a: colon # and hash"
timeout: 30
---

# yaml-words

Body text.
"#,
    )
    .unwrap();

    let parser = MarkdownCommandParser::new().unwrap();
    let parsed = parser.parse_file(&path).await.unwrap();
    let def = &parsed.definition;
    assert_eq!(def.name, "yaml-words");
    assert_eq!(def.version, "0755");
    assert_eq!(def.risk_level, RiskLevel::Medium);
    assert_eq!(def.execution_mode, ExecutionMode::Hybrid);
    assert_eq!(def.permissions, ["read", "yes"]);
    assert_eq!(def.aliases, ["on", "off", "y", "n", "0o17"]);
    assert_eq!(def.timeout, Some(30));
    assert_eq!(
        def.parameters[0].allowed_values,
        Some(vec![
            "yes".to_string(),
            "no".to_string(),
            "true".to_string(),
            "~x".to_string()
        ])
    );

    // `allowed_values` is read but never written (`skip_serializing`), so the
    // written definition is compared with one that has it cleared.
    let written = terraphim_yaml::to_string(def).unwrap();
    let back: CommandDefinition = terraphim_yaml::from_str(&written).unwrap();
    let mut expected = def.clone();
    for p in &mut expected.parameters {
        p.allowed_values = None;
    }
    assert_eq!(back, expected, "{written}");
}
