//! `terraphim-agent librarian` with a real host process on invented text.
#[path = "support/host_isolation.rs"]
mod host_isolation;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::Value;
use tempfile::TempDir;

const UNITS: &str = r#"{"units":{"s-1":{"context":"law","text":"A widget is a small thing."}},"public":["law"],"prompt":"p1","prompts":{}}"#;

/// A host with one check: a layer that holds the word "forbidden" raises the alarm K1.
const HOST: &str = r#"cat "$1/units.json"
while read -r line; do
  case "$line" in
    '{"harvest"'*) echo '[{"kind":"undefined","term":"widget"}]' ;;
    *forbidden*) echo '{"alarms":["K1 forbidden word"],"unchecked":[]}' ;;
    *) echo '{"alarms":[],"unchecked":[]}' ;;
  esac
done
"#;

const PROPOSALS: &str = r#"base_rev: none
proposals:
- {id: C1, op: add_class, class: item_class, gloss: Items, evidence: [{unit: s-1, span: thing}], rationale: r}
- id: T1
  op: add_term
  needs: [C1]
  term: {id: widget, label: widget, context: law, is_a: item_class, definition: {unit: s-1, span: widget, kind: usage}}
  evidence: [{unit: s-1, span: widget}]
  rationale: r
"#;

struct Fixture(TempDir);

impl Fixture {
    /// The agent runs `sh host SOURCES`, so the host script is the file `host` in this folder.
    fn new(host: &str, proposals: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("host"), host).unwrap();
        fs::write(dir.path().join("units.json"), format!("{UNITS}\n")).unwrap();
        fs::write(dir.path().join("proposals.yaml"), proposals).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        let out = host_isolation::isolated_command(env!("CARGO_BIN_EXE_terraphim-agent"))
            .current_dir(self.0.path())
            .args(["librarian", "--host", "sh", "--sources", "."])
            .args(args)
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    }

    fn approve_all(&self) {
        let gate: Value =
            serde_json::from_str(&fs::read_to_string(self.path("run/gate.json")).unwrap()).unwrap();
        let lines: String = gate["proposals"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(id, r)| {
                let sha = r["sha"].as_str().unwrap();
                format!(
                    "- {{id: {id}, sha: {sha}, decision: approve, by: tester, date: 2099-01-02}}\n"
                )
            })
            .collect();
        fs::write(self.path("run/human.yaml"), lines).unwrap();
    }
}

#[test]
fn a_change_reaches_the_store_only_after_the_gate_and_a_decision() {
    let f = Fixture::new(HOST, PROPOSALS);
    let (ok, out) = f.run(&["harvest", "store", "run"]);
    assert!(
        ok && out.contains("candidates undefined=1 against none"),
        "{out}"
    );

    let (ok, out) = f.run(&["gate", "store", "proposals.yaml", "run"]);
    assert!(ok && out.contains("clean 2 of 2"), "{out}");
    let mode = fs::metadata(f.path("run/gate.json")).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o600);

    let (ok, out) = f.run(&["status", "proposals.yaml", "run"]);
    assert!(ok && out.contains("human-queue\tC1\tadd_class"), "{out}");
    let (ok, out) = f.run(&["apply", "store", "proposals.yaml", "run"]);
    assert!(ok && out.contains("nothing approved"), "{out}");
    assert!(!f.path("store/HEAD").exists());

    f.approve_all();
    let (ok, out) = f.run(&["apply", "store", "proposals.yaml", "run"]);
    assert!(ok && out.contains("applied 2: revision none -> "), "{out}");
    let head = fs::read_to_string(f.path("store/HEAD")).unwrap();
    let term = format!("store/revs/{}/concepts/widget.md", head.trim());
    assert!(f.path(&term).exists());

    let (ok, out) = f.run(&["gate", "store", "proposals.yaml", "run"]);
    assert!(!ok && out.contains("stale"), "{out}");
}

#[test]
fn a_judge_accept_counts_only_under_the_prompt_that_the_host_names() {
    let f = Fixture::new(HOST, PROPOSALS);
    let (ok, out) = f.run(&["gate", "store", "proposals.yaml", "run"]);
    assert!(ok, "{out}");
    let gate: Value =
        serde_json::from_str(&fs::read_to_string(f.path("run/gate.json")).unwrap()).unwrap();
    let sha = gate["proposals"]["T1"]["sha"].as_str().unwrap();
    for (prompt, state) in [("old", "pending-judge\tT1"), ("p1", "judge-accepted\tT1")] {
        let line = serde_json::json!({"id": "T1", "sha": sha, "status": "ok", "verdict": "accept",
            "confidence": 5, "criteria": {"attested": "pass"}, "prompt_sha": prompt});
        fs::write(f.path("run/verdicts.jsonl"), format!("{line}\n{line}\n")).unwrap();
        let (ok, out) = f.run(&["status", "proposals.yaml", "run"]);
        assert!(ok && out.contains(state), "{prompt}: {out}");
    }
}

#[test]
fn an_alarm_of_the_host_refuses_the_proposal_even_with_an_approval() {
    let bad = PROPOSALS.replace("gloss: Items", "gloss: forbidden");
    let f = Fixture::new(HOST, &bad);
    let (ok, out) = f.run(&["gate", "store", "proposals.yaml", "run"]);
    assert!(ok && out.contains("clean 0 of 2"), "{out}");
    assert!(
        out.contains("REFUSED\tC1") && out.contains("K1 forbidden word"),
        "{out}"
    );
    f.approve_all();
    let (_, out) = f.run(&["apply", "store", "proposals.yaml", "run"]);
    assert!(out.contains("refused-gate\tC1"), "{out}");
    assert!(!f.path("store/HEAD").exists(), "{out}");
}

#[test]
fn a_host_that_stops_ends_the_command_and_leaves_no_gate_report() {
    let f = Fixture::new("cat \"$1/units.json\"\n", PROPOSALS);
    let (ok, out) = f.run(&["gate", "store", "proposals.yaml", "run"]);
    assert!(!ok && out.contains("the store is unchanged"), "{out}");
    assert!(!f.path("run/gate.json").exists());

    let f = Fixture::new("true\n", PROPOSALS);
    let (ok, out) = f.run(&["gate", "store", "proposals.yaml", "run"]);
    assert!(!ok && out.contains("the host gave no units"), "{out}");
}

/// Every action with `--robot`: stdout is one JSON envelope, also when the command fails.
#[test]
fn robot_mode_answers_with_one_json_envelope() {
    let robot = |f: &Fixture, args: &[&str]| -> (bool, Value) {
        let out = host_isolation::isolated_command(env!("CARGO_BIN_EXE_terraphim-agent"))
            .current_dir(f.0.path())
            .args(["--robot", "librarian", "--host", "sh", "--sources", "."])
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let json = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}: {text}"));
        (out.status.success(), json)
    };
    let f = Fixture::new(HOST, PROPOSALS);
    let (ok, r) = robot(&f, &["harvest", "store", "run"]);
    assert!(ok && r["success"] == true, "{r}");
    assert_eq!(r["data"]["candidates"]["undefined"], 1, "{r}");
    let (ok, r) = robot(&f, &["gate", "store", "proposals.yaml", "run"]);
    assert!(ok && r["data"]["proposals"]["T1"]["clean"] == true, "{r}");
    let (ok, r) = robot(&f, &["status", "proposals.yaml", "run"]);
    assert!(ok, "{r}");
    assert_eq!(
        r["data"]["states"][0],
        serde_json::json!({"id": "C1", "op": "add_class", "state": "human-queue"})
    );
    let (ok, r) = robot(&f, &["apply", "store", "proposals.yaml", "run"]);
    assert!(ok && r["data"]["to"].is_null(), "{r}");
    f.approve_all();
    let (ok, r) = robot(&f, &["apply", "store", "proposals.yaml", "run"]);
    let head = fs::read_to_string(f.path("store/HEAD")).unwrap();
    assert!(ok && r["data"]["to"] == head.trim(), "{r}");
    assert_eq!(r["data"]["applied"].as_array().unwrap().len(), 2, "{r}");

    let (ok, r) = robot(&f, &["gate", "store", "proposals.yaml", "run"]);
    assert!(!ok && r["success"] == false, "{r}");
    assert!(r["errors"][0].to_string().contains("stale"), "{r}");
    let f = Fixture::new("cat \"$1/units.json\"\n", PROPOSALS);
    let (ok, r) = robot(&f, &["gate", "store", "proposals.yaml", "run"]);
    assert!(!ok && r["success"] == false, "{r}");
    assert!(
        r["errors"][0]
            .to_string()
            .contains("the store is unchanged"),
        "{r}"
    );
}
