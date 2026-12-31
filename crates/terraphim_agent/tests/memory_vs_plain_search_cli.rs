//! CLI extension of the existing judge-free memory benchmark (#255).
//! Reuses tests/fixtures/memory_bench without changing its frozen files.
//! Source: survey of memory in 124 agents, 26 Dec 2026. The fixture queries
//! occur verbatim in expected corpus items, so this is a regression smoke test
//! rather than a general retrieval-quality comparison.
//!
//! The role has no knowledge graph, so `memory retrieve` takes its lexical
//! fallback. The comparison is that fallback against two other lexical
//! baselines, token overlap and SQLite FTS5 ranked by BM25: it covers capture, persistence and the fallback path, and says nothing about
//! knowledge-graph retrieval or what memory adds over plain search.

#[path = "support/host_isolation.rs"]
mod host_isolation;

use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

struct Profile {
    root: tempfile::TempDir,
}

impl Profile {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let role = |name: &str| {
            json!({
                "shortname": name,
                "name": name,
                "relevance_function": "title-scorer",
                "terraphim_it": false,
                "theme": "lumen",
                "kg": null,
                "haystacks": [],
                "llm_provider": null,
                "llm_auto_summarize": false,
                "llm_system_prompt": null,
                "extra": {}
            })
        };
        let config = json!({
            "id": "Server",
            "global_shortcut": "Ctrl+Shift+T",
            "roles": {
                "Memory Plain": role("Memory Plain")
            },
            "default_role": "Memory Plain",
            "selected_role": "Memory Plain"
        });
        fs::write(root.path().join("roles.json"), config.to_string()).unwrap();
        fs::create_dir_all(root.path().join("home")).unwrap();
        Self { root }
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_raw(&[&["--format", "json"], args].concat())
    }

    fn run_raw(&self, args: &[&str]) -> Output {
        let p = self.path();
        let mut cmd = host_isolation::isolated_command(env!("CARGO_BIN_EXE_terraphim-agent"));
        cmd.arg("--config")
            .arg(p.join("roles.json"))
            .args(args)
            .current_dir(p)
            .env("HOME", p.join("home"))
            .env("XDG_CONFIG_HOME", p.join("config"))
            .env("XDG_DATA_HOME", p.join("data"))
            .env("XDG_CACHE_HOME", p.join("cache"))
            .env("XDG_STATE_HOME", p.join("state"))
            .env("TERRAPHIM_DEFAULT_DATA_PATH", p.join("data"));
        cmd.output().expect("run real CLI")
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("JSON CLI output")
    }

    fn capture(&self, content: &str, provenance: &str) -> String {
        self.json(&[
            "memory",
            "capture",
            "--content",
            content,
            "--provenance-tag",
            provenance,
        ])["memory_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn retrieve(&self, query: &str, role: &str) -> Vec<Value> {
        self.json(&[
            "memory", "retrieve", query, "--json", "--role", role, "--limit", "5",
        ])
        .as_array()
        .unwrap()
        .clone()
    }
}

fn fixture(name: &str) -> Vec<Value> {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/memory_bench")
        .join(name);
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn tokens(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect()
}

#[test]
fn real_learnings_persist_and_match_a_plain_lexical_baseline_at_five() {
    let p = Profile::new();
    let corpus = fixture("corpus.jsonl");
    let queries = fixture("queries.jsonl");
    assert_eq!(corpus.len(), 56);
    assert_eq!(queries.len(), 50);

    let first_query = queries[0]["query"].as_str().unwrap();
    assert!(p.retrieve(first_query, "Memory Plain").is_empty());

    let mut saved = Vec::new();
    for item in &corpus {
        let content = item["content"].as_str().unwrap();
        let id = item["id"].as_str().unwrap();
        let memory_id = p.capture(content, &format!("fixture:{id}"));
        saved.push((id.to_owned(), memory_id, content.to_owned()));
    }
    for (_, memory_id, content) in &saved {
        let shown = p.json(&["memory", "show", memory_id]);
        assert_eq!(shown["memory_item"]["content"].as_str().unwrap(), content);
    }

    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE VIRTUAL TABLE fts USING fts5(id UNINDEXED, content)")
        .expect("SQLite with FTS5");
    for (id, _, content) in &saved {
        db.execute("INSERT INTO fts VALUES (?1, ?2)", [id, content])
            .unwrap();
    }
    let mut fts = db
        .prepare("SELECT id FROM fts WHERE fts MATCH ?1 ORDER BY bm25(fts) LIMIT 5")
        .unwrap();

    let mut memory_hits = 0;
    let mut baseline_hits = 0;
    let mut sqlite_hits = 0;
    for q in &queries {
        let query = q["query"].as_str().unwrap();
        let expected: BTreeSet<&str> = q["expected_ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();

        let rows = p.retrieve(query, "Memory Plain");
        if rows.iter().any(|r| {
            saved.iter().any(|(id, memory_id, _)| {
                r["id"].as_str() == Some(memory_id.as_str()) && expected.contains(id.as_str())
            })
        }) {
            memory_hits += 1;
        }

        // Plain lexical baseline over exactly the same text.
        let qt = tokens(query);
        let mut ranked: Vec<(usize, &str)> = saved
            .iter()
            .map(|(id, _, content)| (qt.intersection(&tokens(content)).count(), id.as_str()))
            .filter(|(score, _)| *score > 0)
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        if ranked.iter().take(5).any(|(_, id)| expected.contains(id)) {
            baseline_hits += 1;
        }

        // SQLite FTS5 baseline: any query token, ranked by BM25.
        let expr = qt
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(" OR ");
        let found: Vec<String> = fts
            .query_map([expr], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        if found.iter().any(|id| expected.contains(id.as_str())) {
            sqlite_hits += 1;
        }
    }
    eprintln!(
        "Hit@5 over {} queries: memory {memory_hits}, plain lexical baseline {baseline_hits}, SQLite FTS5 {sqlite_hits}",
        queries.len()
    );
    // Observed on 3.1.3: 50/50 for plain memory retrieval.
    assert!(memory_hits >= 45, "memory Hit@5 regressed: {memory_hits}");
    assert!(baseline_hits > 0, "baseline returned no relevant items");
    assert!(
        memory_hits >= baseline_hits,
        "memory Hit@5 {memory_hits} fell below lexical baseline {baseline_hits}"
    );
    assert!(sqlite_hits >= 45, "SQLite FTS5 baseline: {sqlite_hits}");
    assert!(
        memory_hits >= sqlite_hits,
        "memory Hit@5 {memory_hits} fell below SQLite FTS5 {sqlite_hits}"
    );

    assert!(p.retrieve("zqxjvunrelated01", "Memory Plain").is_empty());
}

#[test]
fn folder_search_finds_existing_file() {
    let p = Profile::new();
    let folder = p.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let mut expected = BTreeSet::new();
    for item in fixture("corpus.jsonl") {
        let id = item["id"].as_str().unwrap().to_owned();
        let content = item["content"].as_str().unwrap();
        fs::write(folder.join(format!("{id}.md")), content).unwrap();
        if content.to_lowercase().contains("redis-server") {
            expected.insert(id);
        }
    }
    assert!(!expected.is_empty());

    let out = p.run_raw(&[
        "--robot",
        "search",
        "redis-server",
        "--folder",
        folder.to_str().unwrap(),
        "--limit",
        "5",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: Value = serde_json::from_slice(&out.stdout).expect("JSON CLI output");
    let chunks = body["data"]["chunks"].as_array().unwrap();
    assert!(!chunks.is_empty());
    for chunk in chunks {
        let source = Path::new(chunk["source"].as_str().unwrap());
        let stem = source.file_stem().and_then(|s| s.to_str()).unwrap();
        assert!(expected.contains(stem), "unexpected source {source:?}");
    }
}

#[test]
fn separate_data_roots_do_not_expose_real_learnings() {
    let a = Profile::new();
    let b = Profile::new();
    let corpus = fixture("corpus.jsonl");
    let private = corpus[1]["content"].as_str().unwrap();
    let other = corpus[0]["content"].as_str().unwrap();
    let id = a.capture(private, "store-a");
    b.capture(other, "store-b");

    assert_eq!(
        a.json(&["memory", "show", &id])["memory_item"]["content"].as_str(),
        Some(private)
    );
    let shown = b.run(&["memory", "show", &id]);
    let body: Value = serde_json::from_slice(&shown.stdout).unwrap();
    // 3.1.3 exits zero here but reports a structured not-found response.
    assert_eq!(body["status"], "error");
    assert!(body.get("memory_item").is_none());
    assert!(
        b.retrieve("git push", "Memory Plain")
            .iter()
            .all(|r| r["content"].as_str() != Some(private))
    );
}

#[test]
fn learned_correction_is_returned_with_the_original_failure() {
    let p = Profile::new();
    let corpus = fixture("corpus.jsonl");
    let item = corpus
        .iter()
        .find(|i| i["item_type"] == "LessonLearned")
        .unwrap();
    let text = item["content"].as_str().unwrap();
    let (before, after) = text.split_once("\nCorrected: ").unwrap();
    let old = before.split_once(": ").unwrap().1;
    let new = after.split("\nContext:").next().unwrap();

    let captured = p.run(&[
        "learn",
        "capture",
        old,
        "--error",
        "historical failure",
        "--exit-code",
        "1",
    ]);
    assert!(captured.status.success());
    // The learning ID is recorded in the isolated store.
    let mut ids = Vec::new();
    collect_learning_ids(p.path(), &mut ids);
    assert_eq!(ids.len(), 1, "expected one captured learning: {ids:?}");
    let corrected = p.run(&["learn", "correct", "--correction", new, &ids[0]]);
    assert!(
        corrected.status.success(),
        "{}",
        String::from_utf8_lossy(&corrected.stderr)
    );
    let queried = p.run(&["learn", "query", old]);
    assert!(queried.status.success());
    let output = String::from_utf8_lossy(&queried.stdout);
    assert!(!output.contains("No learnings matching"));
    // The header echoes the query, so look for `old` on an entry line only.
    assert!(
        output
            .lines()
            .any(|l| (l.starts_with("  [P] ") || l.starts_with("  [G] ")) && l.contains(old)),
        "no entry line holds the original failure: {output}"
    );
    assert!(output.contains(new));
}

fn collect_learning_ids(dir: &Path, ids: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_learning_ids(&path, ids);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some(id) = name
                .strip_prefix("learning-")
                .and_then(|n| n.strip_suffix(".md"))
        {
            ids.push(id.to_owned());
        }
    }
}

/// Known gap (3.1.3): `memory retire` only writes a proposal, so the old memory
/// remains retrievable. Invert the last assertion when the gap is closed.
#[test]
fn retire_does_not_yet_hide_memory() {
    let p = Profile::new();
    let corpus = fixture("corpus.jsonl");
    let old = corpus[1]["content"].as_str().unwrap();
    let id = p.capture(old, "superseded");
    assert!(
        p.retrieve("git push", "Memory Plain")
            .iter()
            .any(|r| r["id"].as_str() == Some(id.as_str())),
        "memory must be retrievable before retirement"
    );
    let retired = p.run(&[
        "memory",
        "retire",
        "--lesson-id",
        &id,
        "--reason",
        "superseded",
    ]);
    assert!(
        retired.status.success(),
        "{}",
        String::from_utf8_lossy(&retired.stderr)
    );
    assert!(
        p.retrieve("git push", "Memory Plain")
            .iter()
            .any(|r| r["id"].as_str() == Some(id.as_str())),
        "retire now hides the memory: invert this assertion"
    );
}
