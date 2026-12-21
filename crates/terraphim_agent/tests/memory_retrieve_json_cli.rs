//! `terraphim-agent memory retrieve <query> --json` (terraphim-clients#589).
//!
//! Every test runs the real binary under the hermetic environment from
//! `support::cli_test_env`, over a temporary memory store the library writes
//! and a temporary role configuration. The role `Memory KG` points at a
//! thesaurus written to a temporary directory; the role `Memory Plain`
//! configures no knowledge graph; the role `Memory Broken` configures one at a
//! directory that does not exist. No mocks.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use terraphim_memory::{Capture, Memory, RetrievalPath, RetrievedRecord, Trust};

mod support;
use support::cli_test_env::{create_hermetic_root, set_hermetic_env_with_role_config};

const KG_ROLE: &str = "Memory KG";
const PLAIN_ROLE: &str = "Memory Plain";
const BROKEN_ROLE: &str = "Memory Broken";

/// Names the `bun` concept twice (`bun`, `bunx`) and `install` once, so the
/// item has the two concept matches the rolegraph needs to index it.
const BUN_LESSON: &str = "bun install is the sanctioned way; run scripts with bunx";

/// A temporary root holding the hermetic profile, the store, the thesaurus
/// and the role configuration. Removed on drop.
struct Fixture {
    root: PathBuf,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = create_hermetic_root().expect("hermetic root");
        let kg = root.join("kg");
        fs::create_dir_all(&kg).unwrap();
        fs::write(
            kg.join("bun.md"),
            "# bun\n\nThe JavaScript runtime and package manager.\n\nsynonyms:: package manager, bunx\n",
        )
        .unwrap();
        fs::write(
            kg.join("install.md"),
            "# install\n\nAdd a dependency.\n\nsynonyms:: add dependency\n",
        )
        .unwrap();

        let config = root.join("role-config.json");
        fs::write(&config, role_config(&kg).to_string()).unwrap();
        Self { root, config }
    }

    fn memory(&self) -> Memory {
        Memory::open(&self.root.join("data")).expect("store")
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim-agent"));
        cmd.args(args);
        set_hermetic_env_with_role_config(&mut cmd, &self.root, Some(&self.config))
            .expect("hermetic env");
        cmd.output().expect("failed to run terraphim-agent")
    }

    /// Run `memory retrieve <query> --json` plus `extra`, require success and
    /// return stdout parsed as the documented array.
    fn retrieve(&self, query: &str, extra: &[&str]) -> (String, Vec<RetrievedRecord>) {
        let mut args = vec!["memory", "retrieve", query, "--json"];
        args.extend_from_slice(extra);
        let output = self.run(&args);
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(
            output.status.success(),
            "memory retrieve {args:?} failed with {:?}.\nstdout: {stdout}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let records = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("stdout must be the documented array: {e}\n{stdout}"));
        (stdout, records)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn role(name: &str, kg: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "shortname": name,
        "name": name,
        "relevance_function": "title-scorer",
        "terraphim_it": false,
        "theme": "lumen",
        "kg": kg,
        "haystacks": [],
        "llm_provider": null,
        "llm_auto_summarize": false,
        "llm_system_prompt": null,
        "extra": {}
    })
}

fn role_config(kg: &Path) -> serde_json::Value {
    let kg_role = role(
        KG_ROLE,
        serde_json::json!({
            "automata_path": null,
            "knowledge_graph_local": {"input_type": "markdown", "path": kg},
            "public": false,
            "publish": false
        }),
    );
    let broken_role = role(
        BROKEN_ROLE,
        serde_json::json!({
            "automata_path": null,
            "knowledge_graph_local": {"input_type": "markdown", "path": kg.join("missing")},
            "public": false,
            "publish": false
        }),
    );
    serde_json::json!({
        "id": "Server",
        "global_shortcut": "Ctrl+Shift+T",
        "roles": {
            KG_ROLE: kg_role,
            PLAIN_ROLE: role(PLAIN_ROLE, serde_json::Value::Null),
            BROKEN_ROLE: broken_role
        },
        "default_role": KG_ROLE,
        "selected_role": KG_ROLE
    })
}

/// The field names every element must carry, and no others.
fn field_names(stdout: &str) -> Vec<BTreeSet<String>> {
    let value: serde_json::Value = serde_json::from_str(stdout).unwrap();
    value
        .as_array()
        .expect("top level must be an array")
        .iter()
        .map(|item| item.as_object().unwrap().keys().cloned().collect())
        .collect()
}

const FIELDS: [&str; 7] = [
    "concept",
    "content",
    "id",
    "retrieval",
    "score",
    "source",
    "trust",
];

#[test]
fn kg_role_returns_the_documented_schema_through_the_thesaurus() {
    let fixture = Fixture::new();
    let memory = fixture.memory();
    let saved = memory.capture(&Capture::new(BUN_LESSON)).unwrap();
    memory
        .capture(&Capture::new("quarterly revenue forecast"))
        .unwrap();

    // The query shares no word with the lesson; only the thesaurus links
    // "package manager" to the `bun` concept.
    let (stdout, records) = fixture.retrieve("package manager", &["--role", KG_ROLE]);

    let expected: BTreeSet<String> = FIELDS.iter().map(|f| f.to_string()).collect();
    assert_eq!(field_names(&stdout), vec![expected]);
    let record = &records[0];
    assert_eq!(record.id, saved.id);
    assert_eq!(record.content, BUN_LESSON);
    assert_eq!(record.source, format!("memory://{}", saved.id));
    assert_eq!(record.concept.as_deref(), Some("bun"));
    assert_eq!(record.trust, Trust::Derived);
    assert!(record.score > 0);
    assert_eq!(record.retrieval, RetrievalPath::Kg);
}

#[test]
fn role_without_a_thesaurus_uses_the_fallback_and_says_so() {
    let fixture = Fixture::new();
    let memory = fixture.memory();
    let both = memory.capture(&Capture::new(BUN_LESSON)).unwrap();
    let one = memory.capture(&Capture::new("prefer bun")).unwrap();
    memory
        .capture(&Capture::new("quarterly revenue forecast"))
        .unwrap();

    let (stdout, records) = fixture.retrieve("BUN install", &["--role", PLAIN_ROLE]);

    let expected: BTreeSet<String> = FIELDS.iter().map(|f| f.to_string()).collect();
    assert_eq!(field_names(&stdout), vec![expected.clone(), expected]);
    let ids: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec![both.id.as_str(), one.id.as_str()]);
    assert_eq!(
        records.iter().map(|r| r.score).collect::<Vec<_>>(),
        vec![2, 1]
    );
    assert!(records.iter().all(|r| r.concept.is_none()
        && r.trust == Trust::Derived
        && r.retrieval == RetrievalPath::Fallback));
    assert!(
        stdout.contains("\"concept\":null"),
        "concept is present as null on the fallback path: {stdout}"
    );
}

#[test]
fn nothing_matching_prints_an_empty_array_and_exits_zero() {
    let fixture = Fixture::new();
    fixture.memory().capture(&Capture::new(BUN_LESSON)).unwrap();

    for role in [KG_ROLE, PLAIN_ROLE] {
        let (stdout, records) = fixture.retrieve("kubernetes", &["--role", role]);
        assert_eq!(stdout, "[]", "role {role}");
        assert!(records.is_empty());
    }

    // An empty store as well, on the default (selected) role.
    let empty = Fixture::new();
    let (stdout, _) = empty.retrieve("package manager", &[]);
    assert_eq!(stdout, "[]");
}

#[test]
fn limit_defaults_to_ten_and_can_be_set() {
    let fixture = Fixture::new();
    let memory = fixture.memory();
    for n in 0..12 {
        memory
            .capture(&Capture::new(&format!("bun lesson number {n}")))
            .unwrap();
    }

    let (_, records) = fixture.retrieve("bun", &["--role", PLAIN_ROLE]);
    assert_eq!(records.len(), 10);
    let (_, records) = fixture.retrieve("bun", &["--role", PLAIN_ROLE, "--limit", "3"]);
    assert_eq!(records.len(), 3);
}

#[test]
fn configuration_errors_exit_non_zero_with_a_message() {
    let fixture = Fixture::new();
    fixture.memory().capture(&Capture::new(BUN_LESSON)).unwrap();

    let output = fixture.run(&[
        "memory",
        "retrieve",
        "bun",
        "--json",
        "--role",
        "No Such Role",
    ]);

    assert!(!output.status.success(), "an unknown role must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("No Such Role"),
        "the message must name the role: {stderr}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout)
            .trim()
            .starts_with('['),
        "a configuration error must not print a result array"
    );

    let output = fixture.run(&["memory", "retrieve", "bun", "--json", "--role", BROKEN_ROLE]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a knowledge graph that cannot be loaded must fail, not fall back.\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("no knowledge graph available for role 'Memory Broken'"),
        "the message must say why: {stderr}"
    );
}

#[test]
fn help_documents_the_schema() {
    let fixture = Fixture::new();
    let output = fixture.run(&["memory", "retrieve", "--help"]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    for needle in [
        "--json",
        "--limit",
        "[default: 10]",
        "--role",
        "\"owner\" | \"verified\" | \"derived\" | \"untrusted\"",
        "\"kg\"",
        "\"fallback\"",
        "`[]`",
    ] {
        assert!(help.contains(needle), "help must mention {needle}:\n{help}");
    }
    for field in FIELDS {
        assert!(help.contains(field), "help must document {field}:\n{help}");
    }
}
