//! `terraphim-agent librarian` with a real host process on invented text.
#[path = "support/host_isolation.rs"]
mod host_isolation;

use std::collections::BTreeMap;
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

    /// Every file below `name`, with its bytes.
    fn files(&self, name: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut dirs = vec![self.path(name)];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    files.insert(path.clone(), fs::read(path).unwrap());
                }
            }
        }
        files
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

#[test]
fn audit_compares_named_revisions_without_writing_or_disclosing_sources() {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use terraphim_librarian::{Concept, Layer, Quote, QuoteKind, Store};

    let host = HOST.replace(
        "*forbidden*)",
        r#"*changed*) echo '{"alarms":["SECRET new","SECRET common"],"unchecked":["SECRET new"]}' ;;
    *old*) echo '{"alarms":["SECRET old","SECRET common"],"unchecked":["SECRET old"]}' ;;
    *forbidden*)"#,
    );
    let f = Fixture::new(&host, PROPOSALS);
    let store = Store::open(f.path("store"));
    let mut layer = Layer::default();
    layer.data.classes.insert("item".into(), "Items".into());
    let concept = |id: &str, context: &str| Concept {
        id: id.into(),
        label: id.into(),
        synonyms: vec![],
        context: context.into(),
        is_a: "item".into(),
        is_a_reason: None,
        quote: Quote {
            unit: id.into(),
            span: "widget".into(),
            kind: QuoteKind::Usage,
        },
        gloss: None,
        relations: vec![],
    };
    layer.concepts.insert("old".into(), concept("old", "law"));
    layer
        .concepts
        .insert("locked".into(), concept("locked", "law"));
    let first = store.commit(None, &layer).unwrap();
    layer.concepts.clear();
    for id in [
        "root", "new", "past", "missing", "locked", "hidden", "changed",
    ] {
        layer.concepts.insert(id.into(), concept(id, "law"));
    }
    layer
        .concepts
        .insert("other".into(), concept("other", "other"));
    let second = store.commit(Some(&first), &layer).unwrap();
    let before = f.files("store");
    let claim = |period: &str, value: u8| json!({"subject":"limit","period":period,"value":value.to_string()});
    let mut hello = json!({
        "units":{
            "root":{"context":"law","text":"widget"},
            "new":{"context":"law","text":"widget"},
            "past":{"context":"law","text":"widget"},
            "other":{"context":"other","text":"widget"},
            "hidden":{"context":"private","text":"SECRET"},
            "changed":{"context":"law","text":"widget"}
        },
        "public":["law","other"],"prompt":"p1","prompts":{},
        "audit":{
            "inaccessible":["locked"],
            "links":{"new":"https://example.org/new","hidden":"https://example.org/SECRET"},
            "approved_sha256":{"changed":format!("{:x}",Sha256::digest("widget"))},
            "revisions":{(second.clone()):{
            "roots":["root","past","other","changed"],
            "superseded":["concept:new"],
            "claims":{"concept:root":claim("2020",1),"concept:new":claim("2020",2),
                      "concept:past":claim("2019",3),"concept:other":claim("2020",4)}
        }}}
    });
    fs::write(f.path("units.json"), format!("{hello}\n")).unwrap();
    let args = ["audit", "store", &second, "--since", &first];
    let (ok, text) = f.run(&args);
    assert!(
        ok && text.contains("cleared failure") && !text.contains("span missing"),
        "{text}"
    );
    hello["units"]["changed"]["text"] = json!("widgets");
    fs::write(f.path("units.json"), format!("{hello}\n")).unwrap();
    let report = || {
        let output = host_isolation::isolated_command(env!("CARGO_BIN_EXE_terraphim-agent"))
            .current_dir(f.0.path())
            .args(["--robot", "librarian", "--host", "sh", "--sources", "."])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("SECRET"));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["data"].clone()
    };
    let data = report();
    assert_eq!(data, report());
    assert_eq!(data["revision"], second);
    let findings = data["findings"].as_array().unwrap();
    let matching = |reason: &str| findings.iter().filter(|f| f["reason"] == reason).count();
    assert_eq!(matching("source missing"), 1);
    assert_eq!(matching("span missing"), 1);
    assert_eq!(matching("source changed since approval"), 1);
    assert_eq!(matching("source inaccessible"), 2);
    assert_eq!(matching("explicitly superseded"), 1);
    assert_eq!(matching("disconnected concept"), 4);
    let conflicts: Vec<_> = findings
        .iter()
        .filter(|f| f["category"] == "possible_conflict")
        .collect();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0]["ids"], json!(["concept:new", "concept:root"]));
    assert_eq!(conflicts[0]["links"], json!(["https://example.org/new"]));
    assert_eq!(matching("host alarm"), 2);
    for change in ["appeared", "cleared"] {
        let delta = data["comparison"][change].as_array().unwrap();
        for reason in ["host alarm", "host check incomplete"] {
            assert_eq!(delta.iter().filter(|f| f["reason"] == reason).count(), 1);
        }
        assert!(!delta.iter().any(|f| f["ids"] == json!(["concept:locked"])));
    }

    assert!(
        data["comparison"]["cleared"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["ids"] == json!(["concept:old"]))
    );
    hello["audit"]["unexpected"] = json!(true);
    fs::write(f.path("units.json"), format!("{hello}\n")).unwrap();
    assert!(f.run(&["status", "proposals.yaml", "run"]).0);
    assert!(!f.run(&args).0);

    assert!(!f.run(&["audit", "store", "../HEAD"]).0);
    assert_eq!(before, f.files("store"));
}

#[test]
fn audit_checks_every_cited_record_and_keeps_structure_findings() {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use terraphim_librarian::model::{
        Cite, Event, Field, Norm, NormKind, Relation, Requirement, RequirementKind, Threshold,
        XmlTerm,
    };
    use terraphim_librarian::{Concept, Layer, Quote, QuoteKind, Store};

    let f = Fixture::new(HOST, PROPOSALS);
    let store = Store::open(f.path("store"));
    let concept = |id: &str, unit: &str| Concept {
        id: id.into(),
        label: id.into(),
        synonyms: vec![],
        context: "law".into(),
        is_a: "item".into(),
        is_a_reason: None,
        quote: Quote {
            unit: unit.into(),
            span: "widget".into(),
            kind: QuoteKind::Usage,
        },
        gloss: None,
        relations: vec![],
    };
    let cite = |unit: &str, span: &str| Cite {
        unit: unit.into(),
        span: span.into(),
    };
    let norm = |id: &str, span: &str| Norm {
        id: id.into(),
        kind: NormKind::Duty,
        actor: Some("actor".into()),
        action: "action".into(),
        conditions: vec!["condition".into()],
        limit: None,
        from_event: None,
        source: cite("s", span),
    };
    let requirement = |id: &str, unit: &str| Requirement {
        id: id.into(),
        kind: RequirementKind::Rule,
        norm: None,
        source: cite(unit, "widget"),
    };
    let marked = |unit: &str, points_to: Option<&str>| XmlTerm {
        label: "SECRET label".into(),
        unit: unit.into(),
        disposition: "out-of-scope".into(),
        reason: None,
        points_to: points_to.map(Into::into),
    };
    let mut layer = Layer::default();
    layer.data.classes.insert("item".into(), "Items".into());
    for id in ["actor", "action", "condition", "happening", "choice"] {
        layer.concepts.insert(id.into(), concept(id, "s"));
    }
    // Concepts joined only by a parent link or a typed relation are connected.
    for id in ["parent", "child", "from", "to"] {
        layer.concepts.insert(id.into(), concept(id, "s"));
    }
    layer.concepts.get_mut("child").unwrap().is_a = "parent".into();
    layer.concepts.get_mut("from").unwrap().relations = vec![Relation {
        kind: "part_of".into(),
        to: "to".into(),
    }];
    for (id, unit) in [("lone", "gone"), ("moved", "m"), ("shut", "locked")] {
        layer.concepts.insert(id.into(), concept(id, unit));
    }
    layer.data.norms.insert("n1".into(), norm("n1", "must"));
    layer.data.norms.insert("n2".into(), norm("n2", "shall"));
    layer.data.events.insert(
        "e1".into(),
        Event {
            id: "e1".into(),
            term: "happening".into(),
            source: cite("s", "never said"),
        },
    );
    layer.data.fields.insert(
        "Thing.choice".into(),
        Field {
            id: "Thing.choice".into(),
            kind: "enum".into(),
            enum_of: Some("choice".into()),
            requirements: vec![],
            system_supplied: Some("clock".into()),
        },
    );
    for (id, unit) in [("r1", "locked"), ("r2", "unhashed")] {
        layer
            .data
            .requirements
            .insert(id.into(), requirement(id, unit));
    }
    // Unit keys are free text and may name a withheld document, here by both restriction routes.
    layer.data.xml_terms = vec![
        marked("SECRET/listed", None),
        marked("SECRET/before", None),
        marked("s", Some("SECRET/private-before")),
    ];
    let first = store.commit(None, &layer).unwrap();

    layer.data.norms.insert("n2".into(), norm("n2", "must"));
    layer.data.thresholds.insert(
        "t1".into(),
        Threshold {
            id: "t1".into(),
            value: "14".into(),
            written: None,
            unit: "days".into(),
            comparator: "within".into(),
            source: cite("gone", "14 days"),
        },
    );
    layer.data.xml_terms = vec![
        marked("gone", None),
        marked("locked", None),
        marked("edited", None),
        marked("s", Some("target")),
        // A unit id may itself hold the separator.
        marked("s:target", None),
        marked("SECRET/listed", Some("SECRET/private")),
        marked("SECRET/private", Some("SECRET/listed")),
    ];
    // The same claim as before, now cited from a unit the source no longer holds.
    layer.concepts.get_mut("to").unwrap().quote.unit = "redirected".into();
    let second = store.commit(Some(&first), &layer).unwrap();

    let sha = format!("{:x}", Sha256::digest("widget must act"));
    let unit = |context: &str| json!({"context": context, "text": "widget must act"});
    let claim =
        |period: &str, value: &str| json!({"subject": "limit", "period": period, "value": value});
    let metadata = json!({"claims": {
        "norm:n1": claim("1900", "1"), "norm:n2": claim("2020", "2"),
        "concept:from": claim("1950", "1"), "concept:to": claim("1950", "2")
    }});
    // Supersession names a restricted record by its key; the finding must not repeat it.
    let mut superseding = metadata.clone();
    superseding["superseded"] = json!(["xml_term:SECRET/listed"]);
    let hello = json!({
        "units": {
            "s": unit("law"), "m": unit("other"), "edited": unit("law"), "unhashed": unit("law"),
            "SECRET/private": unit("private"), "SECRET/private-before": unit("private")
        },
        "public": ["law", "other"], "prompt": "p1", "prompts": {},
        "audit": {
            "inaccessible": ["locked", "SECRET/listed", "SECRET/before"],
            "links": {"s": "https://example.org/s", "SECRET/private": "https://example.org/SECRET"},
            "approved_sha256": {"s": sha, "m": sha, "edited": "0"},
            "revisions": {(first.clone()): metadata, (second.clone()): superseding}
        }
    });
    fs::write(f.path("units.json"), format!("{hello}\n")).unwrap();
    let before = f.files("store");

    let robot = |args: &[&str]| {
        let output = host_isolation::isolated_command(env!("CARGO_BIN_EXE_terraphim-agent"))
            .current_dir(f.0.path())
            .args(["--robot", "librarian", "--host", "sh", "--sources", "."])
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success(), "{text}");
        assert!(!text.contains("SECRET"), "{text}");
        serde_json::from_str::<Value>(&text).unwrap()["data"].clone()
    };
    // A restricted unit is named by its role and the digest of its key.
    let hidden =
        |role: &str, unit: &str| format!("{role}_ref:{:x}", Sha256::digest(unit.as_bytes()));
    let inaccessible =
        |role: &str, unit: &str| format!("unchecked source inaccessible [{}]", hidden(role, unit));
    let summary = |findings: &Value| {
        let mut lines: Vec<String> = findings
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                let (category, reason) = (&f["category"], &f["reason"]);
                format!("{category} {reason} {}", f["ids"]).replace('"', "")
            })
            .collect();
        lines.sort();
        lines
    };
    let missing =
        |role: &str, unit: &str| format!("failure source missing [{}]", hidden(role, unit));
    let data = robot(&["audit", "store", &second]);
    assert!(data["comparison"].is_null(), "{data}");
    let found = summary(&data["findings"]);
    let mut expected: Vec<String> = [
        "failure source changed since approval [xml_term:edited]",
        "failure source context changed [concept:moved]",
        "failure source missing [concept:lone]",
        "failure source missing [concept:to]",
        "failure source missing [threshold:t1]",
        "failure span missing [event:e1]",
        "suggestion disconnected concept [concept:lone]",
        "suggestion disconnected concept [concept:moved]",
        "suggestion disconnected concept [concept:shut]",
        "unchecked approval hash absent [requirement:r2]",
        "unchecked source inaccessible [concept:shut]",
        "unchecked source inaccessible [requirement:r1]",
    ]
    .map(String::from)
    .into();
    expected.extend([
        // A missing unit has no context to show that its key may be printed.
        missing("xml_term", "gone"),
        missing("xml_points_to", "target"),
        missing("xml_term", "s:target"),
        inaccessible("xml_term", "locked"),
        inaccessible("xml_term", "SECRET/listed"),
        inaccessible("xml_term", "SECRET/private"),
        inaccessible("xml_points_to", "SECRET/listed"),
        inaccessible("xml_points_to", "SECRET/private"),
        format!(
            "failure explicitly superseded [{}]",
            hidden("xml_term", "SECRET/listed")
        ),
    ]);
    expected.sort();
    assert_eq!(found, expected);

    let comparison = robot(&["audit", "store", &second, "--since", &first])["comparison"].clone();
    let cleared = summary(&comparison["cleared"]);
    let appeared = summary(&comparison["appeared"]);
    for line in [
        inaccessible("xml_term", "SECRET/before"),
        inaccessible("xml_points_to", "SECRET/private-before"),
        // Cleared means no longer reported: nothing resolved this conflict.
        "possible_conflict different values for the same subject, context and period \
         [concept:from,concept:to]"
            .into(),
    ] {
        assert!(cleared.contains(&line), "{line}\n{cleared:?}");
    }
    assert!(appeared.contains(&"failure source missing [concept:to]".into()));
    // An unchanged restricted unit keeps one reference, so it is in neither list.
    let kept = inaccessible("xml_term", "SECRET/listed");
    assert!(!appeared.contains(&kept) && !cleared.contains(&kept));

    let (ok, text) = f.run(&["audit", "store", &second, "--since", &first]);
    assert!(ok && !text.contains("SECRET"), "{text}");
    for line in [
        format!("Audit of revision {second}"),
        format!("Compared with {first}"),
        r#"appeared failure: source missing ["threshold:t1"] []"#.into(),
        r#"cleared failure: span missing ["norm:n2"] ["https://example.org/s"]"#.into(),
        format!(
            r#"cleared unchecked: source inaccessible ["{}"] []"#,
            hidden("xml_term", "SECRET/before")
        ),
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\n{text}");
    }

    let mut bare = hello.clone();
    bare.as_object_mut().unwrap().remove("audit");
    fs::write(f.path("units.json"), format!("{bare}\n")).unwrap();
    let data = robot(&["audit", "store", &second]);
    let absent = json!({"category": "unchecked", "reason": "revision metadata absent", "ids": [], "links": []});
    assert!(
        data["findings"].as_array().unwrap().contains(&absent),
        "{data}"
    );
    assert_eq!(before, f.files("store"));
}
