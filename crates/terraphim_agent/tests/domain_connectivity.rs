//! A real Markdown role and a three-leaf graph. No single trail visits every leaf.
mod support;

use serde_json::{Value, json};
use std::process::{Command, Output};
use support::cli_test_env::set_hermetic_env_with_role_config;
use tempfile::tempdir;

fn run(model: Option<&str>, text: &str) -> Output {
    let dir = tempdir().unwrap();
    let kg = dir.path().join("kg");
    std::fs::create_dir(&kg).unwrap();
    for (label, alias) in [
        ("garden", "yard"),
        ("hedge", "hedges"),
        ("rose", "roses"),
        ("iris", "irises"),
        ("tulip", "tulips"),
    ] {
        std::fs::write(
            kg.join(format!("{label}.md")),
            format!("# {label}\n\nsynonyms:: {alias}\n"),
        )
        .unwrap();
    }
    let mut profile: Value =
        serde_json::from_str(include_str!("fixtures/terraphim_engineer_config.json")).unwrap();
    let role = &mut profile["roles"]["Terraphim Engineer"];
    role["kg"]["knowledge_graph_local"]["path"] = json!(kg);
    role["haystacks"][0]["location"] = json!(kg);
    let config = dir.path().join("role.json");
    std::fs::write(&config, profile.to_string()).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
    set_hermetic_env_with_role_config(&mut cmd, dir.path(), Some(&config)).unwrap();
    cmd.arg("--config").arg(config).args([
        "validate",
        "--role",
        "Terraphim Engineer",
        "--connectivity",
        "--json",
    ]);
    if let Some(model) = model {
        let path = dir.path().join("model.json");
        std::fs::write(&path, model).unwrap();
        cmd.arg("--domain-model").arg(path);
    }
    cmd.arg(text).output().unwrap()
}

const MODEL: &str = r#"{"terms":{"g":{"label":"Garden"},"r":{"label":"Rose"},"i":{"label":"Iris"},"t":{"label":"Tulip"}},"relationships":[{"from":"g","to":"r"},{"from":"g","to":"i"},{"from":"g","to":"t"}]}"#;

fn report(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
#[test]
fn branches_bridges_and_aliases() {
    let full = report(run(Some(MODEL), "garden, rose, iris, tulip"));
    assert_eq!(full["mode"], "domain_component");
    assert_eq!(full["connected"], true);
    assert_eq!(full["term_count"], 4);
    assert_eq!(full["relationship_count"], 3);
    assert_eq!(full["component_count"], 1);
    let leaves = report(run(Some(MODEL), "roses, iris, tulips"));
    assert_eq!(leaves["connected"], true);
    assert_eq!(leaves["matched_terms"], json!(["rose", "iris", "tulip"]));
    let legacy = report(run(None, "rose, iris, tulip"));
    assert_eq!(legacy["connected"], false);
    assert!(legacy.get("mode").is_none());
}
#[test]
fn mixed_role_vocabulary_only_counts_domain_terms() {
    let actual = report(run(Some(MODEL), "hedges, roses, iris, hedge"));
    assert_eq!(actual["matched_terms"], json!(["rose", "iris"]));
    assert_eq!(actual["connected"], true);
    assert_eq!(actual["term_count"], 4);
    let unrelated = run(Some(MODEL), "hedge");
    assert!(!unrelated.status.success());
    assert!(unrelated.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unrelated.stderr).contains("No domain terms matched"));
}
#[test]
fn isolated_term_stays_disconnected() {
    let model = MODEL.replace(r#",{"from":"g","to":"i"}"#, "");
    let actual = report(run(Some(&model), "garden, iris"));
    assert_eq!(actual["connected"], false);
    assert_eq!(actual["component_count"], 2);
}
#[test]
fn invalid_models_and_unmatched_queries_fail() {
    for (model, text) in [
        (MODEL.replace("Rose", "Snowdrop"), "garden"),
        (MODEL.replace("Rose", "Tulip"), "garden"),
        (MODEL.replace(r#""to":"i""#, r#""to":"unknown""#), "garden"),
        (
            MODEL.replace(
                r#""i":{"label":"Iris"}"#,
                r#""i":{"label":"Iris"},"i":{"label":"Iris"}"#,
            ),
            "garden",
        ),
        (MODEL.to_owned(), "bicycle"),
    ] {
        let out = run(Some(&model), text);
        assert!(!out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty());
    }
}
