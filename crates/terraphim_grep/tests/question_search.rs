//! Questions that match nothing as a phrase return ranked passages
//! (terraphim-clients#679).
//!
//! Spawns the compiled binary via `CARGO_BIN_EXE_terraphim-grep`. The model is
//! a real HTTP server on a local port that speaks the chat completion protocol
//! and keeps the request.
#![cfg(all(feature = "llm", feature = "code-search"))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, SystemTime};

use serde_json::Value;

/// The binary without the roles, thesauri, keys and proxies of the user who
/// runs the tests.
fn grep_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_terraphim-grep"));
    command
        .current_dir(std::env::temp_dir())
        .env("RUST_LOG", "error")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .env("NO_PROXY", "127.0.0.1");
    for name in [
        "TERRAPHIM_CONFIG",
        "OPENROUTER_API_KEY",
        "OPENROUTER_BASE_URL",
        "OLLAMA_BASE_URL",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        command.env_remove(name);
    }
    command
}

fn grep(root: &Path, args: &[&str]) -> Output {
    grep_command()
        .args(args)
        .arg("--paths")
        .arg(root)
        .output()
        .expect("failed to run terraphim-grep")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "expected JSON ({error})\nstdout: {}\nstderr: {}",
            text(&output.stdout),
            text(&output.stderr)
        )
    })
}

fn search(root: &Path, query: &str, extra: &[&str]) -> Value {
    json(&grep(root, &[&["--json", query][..], extra].concat()))
}

fn chunks(result: &Value) -> &Vec<Value> {
    result["chunks"].as_array().expect("chunks array")
}

fn sources(result: &Value) -> Vec<&str> {
    chunks(result)
        .iter()
        .map(|chunk| chunk["source"].as_str().unwrap())
        .collect()
}

fn write(path: &Path, content: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

const QUESTION: &str = "Why does the watcher drop events?";

/// 90 lines. The words of [`QUESTION`] are on line 50, not as a phrase.
fn watcher_file() -> String {
    (1..=90)
        .map(|line| match line {
            50 => "// events are lost here: the watcher drops them when full\n".to_string(),
            _ => format!("let unrelated_{line} = {line};\n"),
        })
        .collect()
}

/// Lines 41 to 80 of [`watcher_file`], the window with line 50.
fn watcher_passage() -> String {
    let file = watcher_file();
    let lines: Vec<&str> = file.lines().skip(40).take(40).collect();
    lines.join("\n")
}

#[test]
fn a_question_returns_the_passage_that_holds_its_words() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("src/watcher.rs"), watcher_file());
    write(&root.path().join("src/other.rs"), "fn other() {}\n");

    let output = grep(root.path(), &["--json", QUESTION]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stderr), "", "the notice is for text output");
    let result = json(&output);
    assert_eq!(result["matched_by"], "question");
    assert_eq!(result["truncated"], false);
    assert_eq!(result["matches_found"], 1);
    assert_eq!(result["matches_found_is_lower_bound"], false);
    assert_eq!(result["sufficiency"], "SearchOnly");
    assert_eq!(
        result["sufficiency_explanation"],
        "No exact match; returning 1 of 1 passages ranked for the words of the question (pass \
         --answer or --force-rlm to synthesise)."
    );
    assert_eq!(result["stats"]["chunks_returned"], 1);
    assert_eq!(
        result["chunks"],
        serde_json::json!([{
            "content": watcher_passage(),
            "source": "src/watcher.rs",
            "line_start": 41,
            "line_end": 80,
            "relevance_score": 1.0,
            "haystack": "code",
        }])
    );

    let output = grep(root.path(), &[QUESTION]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        text(&output.stderr),
        "No exact match. Showing 1 of 1 passages ranked for the words of the question. Use \
         --exact to turn this off.\n"
    );
    let stdout = text(&output.stdout);
    assert!(stdout.contains("1. src/watcher.rs:41\n"), "{stdout}");
    assert!(stdout.contains("the watcher drops them"), "{stdout}");
    assert!(!stdout.contains("No exact match. Showing"), "{stdout}");
}

/// A search path can be a file. The source is then its name, as for a phrase.
#[test]
fn a_question_about_one_file_searches_that_file() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("watcher.rs");
    write(&file, watcher_file());
    write(&root.path().join("other.rs"), watcher_file());

    let result = search(&file, QUESTION, &[]);
    assert_eq!(result["matched_by"], "question");
    assert_eq!(sources(&result), ["watcher.rs"]);

    let result = search(&file, QUESTION, &["--haystack", "docs"]);
    assert_eq!(result["matched_by"], "phrase");
    assert!(chunks(&result).is_empty());
    let filtered = format!("{QUESTION} *.md");
    let result = search(&file, &filtered, &["--haystack", "code"]);
    assert!(chunks(&result).is_empty());
}

/// Output without the parts that depend on how fast the search was.
fn without_latency(output: &Output) -> (Option<i32>, String, String) {
    let stdout = text(&output.stdout)
        .lines()
        .filter(|line| !line.to_lowercase().contains("latency"))
        .map(|line| format!("{line}\n"))
        .collect();
    (output.status.code(), stdout, text(&output.stderr))
}

/// Each condition on its own: the output must be what `--exact` gives.
#[test]
fn only_a_question_without_an_exact_match_is_ranked() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("watcher.rs"), watcher_file());
    write(
        &root.path().join("phrase.rs"),
        "// the watcher drops them\n// watcher\n",
    );

    for (query, code) in [
        // Matches as a phrase, and other passages hold its words too.
        ("the watcher drops them", 0),
        // One and two words.
        ("watcher_events", 1),
        ("events watcher", 1),
        // Three words, of which one gives terms.
        ("what is watcher_events", 1),
        // The same word three times.
        ("watcher, Watcher! WATCHER?", 1),
        // A file filter is not a word of the question.
        ("events watcher *.rs", 1),
        // A question that no file knows a word of.
        ("Why zebra quagga okapi?", 1),
    ] {
        for format in [&["--json"][..], &[]] {
            let run = |extra: &[&str]| {
                without_latency(&grep(root.path(), &[&[query][..], format, extra].concat()))
            };
            let result = run(&[]);
            assert_eq!(result, run(&["--exact"]), "{query}");
            assert_eq!(result.0, Some(code), "{query}: {result:?}");
            assert_eq!(result.2, "", "{query}");
            let shows_key = result.1.contains("\"matched_by\": \"phrase\"");
            assert_eq!(shows_key, !format.is_empty(), "{query}: {}", result.1);
            assert_eq!(result.1.contains("drops them"), code == 0, "{query}");
        }
    }
}

#[test]
fn exact_turns_the_question_off() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("watcher.rs"), watcher_file());

    for extra in [&["--exact"][..], &["--exact", "--answer"]] {
        let output = grep(root.path(), &[&["--json", QUESTION][..], extra].concat());
        assert_eq!(output.status.code(), Some(1), "{extra:?}");
        let result = json(&output);
        assert_eq!(result["matched_by"], "phrase", "{extra:?}");
        assert_eq!(result["matches_found"], 0, "{extra:?}");
        assert!(chunks(&result).is_empty(), "{extra:?}");
        assert_eq!(result["sufficiency"], "RlmInsufficient", "{extra:?}");
    }
}

#[test]
fn file_name_and_folder_searches_do_not_rank_passages() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("watcher.md"), watcher_file());

    let names = grep(root.path(), &["--files", "--json", QUESTION]);
    assert_eq!(names.status.code(), Some(1));
    assert_eq!(json(&names), serde_json::json!([]));

    let folder = grep_command()
        .args(["--json", QUESTION, "--folder"])
        .arg(root.path())
        .output()
        .unwrap();
    assert_eq!(folder.status.code(), Some(0));
    assert_eq!(
        json(&folder),
        serde_json::json!({"chunks": [], "partial": false})
    );
}

const GRADED_QUESTION: &str = "Is a common zebra like a quagga?";

fn graded_file(n: usize) -> String {
    format!("d{}/f{n:02}.rs", n % 3)
}

/// Of 30 files, three hold every word of [`GRADED_QUESTION`], some hold two and
/// the others only the common one.
fn write_graded_files(root: &Path) {
    for n in 0..30 {
        let words = match n {
            7 | 13 | 22 => "zebra quagga common",
            n if n % 2 == 0 => "zebra common",
            _ => "common",
        };
        write(&root.join(graded_file(n)), format!("// {words}\n"));
    }
}

#[test]
fn a_limit_keeps_the_best_passages_in_file_order() {
    let root = tempfile::tempdir().unwrap();
    write_graded_files(root.path());

    let best = search(root.path(), GRADED_QUESTION, &["-n", "3"]);
    assert_eq!(sources(&best), ["d1/f07.rs", "d1/f13.rs", "d1/f22.rs"]);
    assert_eq!(best["truncated"], true);
    assert_eq!(best["matches_found"], 30);

    let output = grep(root.path(), &[GRADED_QUESTION, "-n", "3"]);
    assert_eq!(
        text(&output.stderr),
        "No exact match. Showing 3 of 30 passages ranked for the words of the question. Use \
         --exact to turn this off.\n"
    );

    let all = search(root.path(), GRADED_QUESTION, &["-n", "30"]);
    assert_eq!(chunks(&all).len(), 30);
    assert_eq!(all["truncated"], false);
    assert!(sources(&all).is_sorted());
}

#[test]
fn modification_times_and_repeated_runs_do_not_change_the_passages() {
    let root = tempfile::tempdir().unwrap();
    write_graded_files(root.path());
    let run = || search(root.path(), GRADED_QUESTION, &["-n", "9"]);
    let set_ages = |age: fn(usize) -> usize| {
        for n in 0..30 {
            let seconds = 1000 + 60 * age(n) as u64;
            std::fs::File::options()
                .write(true)
                .open(root.path().join(graded_file(n)))
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(seconds))
                .unwrap();
        }
    };

    set_ages(|n| n);
    let first = run();
    assert_eq!(chunks(&first).len(), 9);
    set_ages(|n| 30 - n);
    for _ in 0..5 {
        assert_eq!(chunks(&run()), chunks(&first));
    }
}

/// 200 full windows of equal size in 50 files.
fn write_large_tree(root: &Path) {
    for n in 0..50 {
        let line = "the zebra herd passes a quagga in the river\n";
        write(&root.join(format!("f{n:02}.md")), line.repeat(160));
    }
}

#[test]
fn passages_fill_the_token_budget_and_do_not_exceed_it() {
    let root = tempfile::tempdir().unwrap();
    write_large_tree(root.path());
    let question = "Does a quagga follow the zebra?";

    // Without a model, --answer and --force-rlm still return what it would get.
    for (extra, budget) in [
        (&["--search-only"][..], 8_000),
        (&["--answer"], 32_000),
        (&["--force-rlm"], 32_000),
    ] {
        let result = search(root.path(), question, &[&["-n", "500"], extra].concat());
        let costs: Vec<usize> = chunks(&result)
            .iter()
            .map(|chunk| chunk["content"].as_str().unwrap().len().div_ceil(4) + 12)
            .collect();
        let used: usize = costs.iter().sum();
        assert!(used <= budget, "{extra:?}: {used}");
        assert!(used + costs[0] > budget, "{extra:?}: {used} leaves room");
        assert_eq!(result["truncated"], true, "{extra:?}");
        assert_eq!(result["matches_found"], 200, "{extra:?}");
        assert_eq!(result["matched_by"], "question", "{extra:?}");
        let explanation = result["sufficiency_explanation"].as_str().unwrap();
        assert!(
            explanation.to_lowercase().contains("no exact match"),
            "{extra:?}: {explanation}"
        );
    }
}

/// A file with one very long line has a window over every budget.
#[test]
fn a_passage_over_the_budget_is_reported_and_not_returned() {
    let root = tempfile::tempdir().unwrap();
    write(
        &root.path().join("one_line.js"),
        "zebra quagga ".repeat(15_000),
    );

    for extra in [&[][..], &["--answer"]] {
        let args = [&["--json", "Does a quagga follow the zebra?"][..], extra].concat();
        let output = grep(root.path(), &args);
        assert_eq!(output.status.code(), Some(1));
        let result = json(&output);
        assert_eq!(result["matched_by"], "question");
        assert_eq!(result["matches_found"], 1);
        assert_eq!(result["truncated"], true);
        assert!(chunks(&result).is_empty());
        let explanation = result["sufficiency_explanation"].as_str().unwrap();
        assert!(
            explanation.contains("1 passages were ranked"),
            "{explanation}"
        );
    }
}

#[test]
fn a_question_searches_the_files_of_the_phrase_search() {
    let root = tempfile::tempdir().unwrap();
    let words = "watcher\nevents\n";
    for name in [
        "code.rs",
        "notes.md",
        "settings.toml",
        "src/inner.rs",
        "Cargo.lock",
        "image.png",
        "ignored.rs",
        ".hidden.rs",
    ] {
        write(&root.path().join(name), words);
    }
    write(&root.path().join(".ignore"), "ignored.rs\n");
    write(
        &root.path().join("large.rs"),
        words.repeat(256 * 1024 / words.len() + 1),
    );

    for (extra, filter) in [
        (&[][..], ""),
        (&["--haystack", "code"], ""),
        (&["--haystack", "docs"], ""),
        (&["--haystack", "code"], " *.md"),
        (&[], " *.rs"),
        (&[], " src/"),
        (&[], " !src/"),
        (&[], " type:rust"),
    ] {
        let question = search(root.path(), &format!("{QUESTION}{filter}"), extra);
        let phrase = search(root.path(), &format!("watcher{filter}"), extra);
        let context = format!("{extra:?} {filter}");
        assert_eq!(question["matched_by"], "question", "{context}");
        assert_eq!(phrase["matched_by"], "phrase", "{context}");
        assert_eq!(sources(&question), sources(&phrase), "{context}");
        assert_eq!(
            question["skipped_files"], phrase["skipped_files"],
            "{context}"
        );
    }

    let all = search(root.path(), QUESTION, &[]);
    assert_eq!(
        sources(&all),
        ["code.rs", "notes.md", "settings.toml", "src/inner.rs"]
    );
    assert_eq!(all["skipped_files"], serde_json::json!(["large.rs"]));
    let labels: Vec<&Value> = chunks(&all)
        .iter()
        .map(|chunk| &chunk["haystack"])
        .collect();
    assert_eq!(labels, ["code", "docs", "code", "code"]);
}

/// The query syntax reads `src/inner.rs?` as a pattern, which no file matches.
#[test]
fn a_question_mark_after_a_path_is_not_a_file_filter() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("src/inner.rs"), watcher_file());

    let result = search(root.path(), "Which events are lost in src/inner.rs?", &[]);
    assert_eq!(sources(&result), ["src/inner.rs"]);
}

#[test]
fn several_roots_give_one_ranking_and_each_file_once() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("one/a.rs"), watcher_file());
    write(&root.path().join("two/a.rs"), watcher_file());
    write(&root.path().join("two/b.rs"), watcher_file());

    let output = grep_command()
        .args(["--json", QUESTION, "--paths"])
        .args(["one", "two", "."].map(|path| root.path().join(path)))
        .output()
        .unwrap();
    let result = json(&output);
    assert_eq!(sources(&result), ["a.rs", "a.rs", "b.rs"]);
    assert_eq!(result["matches_found"], 3);
}

/// Answers one chat completion request and hands its body to the test.
fn start_model(answer: &str) -> (String, Receiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let body = serde_json::json!({
        "choices": [{
            "message": {"role": "assistant", "content": answer},
            "finish_reason": "stop",
        }]
    })
    .to_string();
    let (sender, requests) = channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line.trim_end().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
            head.push_str(&line);
        }
        assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
        let mut request = vec![0; length];
        reader.read_exact(&mut request).unwrap();
        write!(
            reader.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        sender
            .send(serde_json::from_slice(&request).unwrap())
            .unwrap();
    });
    (url, requests)
}

fn grep_with_model(url: &str, root: &Path, args: &[&str]) -> Output {
    grep_command()
        .env("OPENROUTER_API_KEY", "test-key")
        .env("OPENROUTER_BASE_URL", url)
        .env("OPENROUTER_MODEL", "test-model")
        .args(args)
        .arg("--paths")
        .arg(root)
        .output()
        .expect("failed to run terraphim-grep")
}

const ANSWER: &str = r#"{"answer":"The queue is full.","citations":[],"confidence":0.9}"#;

/// One passage is less than the sufficiency check asks for. It must not stop
/// the call.
#[test]
fn the_model_receives_the_whole_passage() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("watcher.rs"), watcher_file());

    for flags in [
        &["--answer"][..],
        &["--force-rlm"],
        &["--answer", "--force-rlm"],
    ] {
        let (url, requests) = start_model(ANSWER);
        let args = [&["--json", QUESTION][..], flags].concat();
        let output = grep_with_model(&url, root.path(), &args);
        let result = json(&output);
        let request = requests
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{flags:?}: the model was not called: {result}"));

        assert_eq!(output.status.code(), Some(0), "{flags:?}");
        let prompt = request["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains(&watcher_passage()), "{flags:?}: {prompt}");
        assert!(prompt.contains(QUESTION), "{flags:?}: {prompt}");
        assert_eq!(result["matched_by"], "question", "{flags:?}");
        assert_eq!(result["sufficiency"], "RlmSynthesis", "{flags:?}");
        let explanation = result["sufficiency_explanation"].as_str().unwrap();
        assert!(
            explanation.starts_with(
                "No exact match; 1 passages ranked for the words of the question went to the LLM"
            ),
            "{flags:?}: {explanation}"
        );
        if flags.contains(&"--answer") {
            assert_eq!(result["answer"]["answer"], "The queue is full.");
            assert_eq!(result["answer"]["citations"][0]["source"], "watcher.rs");
            assert_eq!(result["answer"]["citations"][0]["line"], 41);
        }
    }
}

#[test]
fn the_model_receives_every_chosen_passage_complete() {
    let root = tempfile::tempdir().unwrap();
    write_large_tree(root.path());

    let (url, requests) = start_model(ANSWER);
    let question = "Does a quagga follow the zebra?";
    let args = ["--json", question, "--answer", "-n", "500"];
    let result = json(&grep_with_model(&url, root.path(), &args));
    let request = requests.recv_timeout(Duration::from_secs(10)).unwrap();

    let prompt = request["messages"][0]["content"].as_str().unwrap();
    assert!(chunks(&result).len() > 50, "{}", chunks(&result).len());
    for (n, chunk) in chunks(&result).iter().enumerate() {
        let passage = format!(
            "[{}] {} (line Some({})):\n{}\n\n",
            n + 1,
            chunk["source"].as_str().unwrap(),
            chunk["line_start"],
            chunk["content"].as_str().unwrap()
        );
        assert!(prompt.contains(&passage), "passage {n} is not complete");
    }
}

/// Without any passage, `--answer` ends as it does for an absent phrase.
#[test]
fn the_model_is_not_called_without_a_passage() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("watcher.rs"), watcher_file());

    let (url, requests) = start_model(ANSWER);
    let args = ["--json", "Why zebra quagga okapi?", "--answer"];
    let output = grep_with_model(&url, root.path(), &args);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(json(&output)["sufficiency"], "RlmInsufficient");
    assert!(requests.try_recv().is_err());
}

#[tokio::test]
async fn the_library_search_stays_a_phrase_search() {
    use std::sync::Arc;
    use terraphim_grep::{GrepOptions, HybridSearcher, MatchedBy, SufficiencyJudge, TerraphimGrep};
    use terraphim_types::Thesaurus;

    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("watcher.rs"), watcher_file());
    let searcher = HybridSearcher::new("test".into(), Thesaurus::new("test".into()))
        .unwrap()
        .with_search_path(root.path().to_path_buf());
    let grep = TerraphimGrep::new(Arc::new(searcher), Arc::new(SufficiencyJudge::default()));

    let phrase = grep.search(QUESTION, GrepOptions::default()).await.unwrap();
    assert!(phrase.chunks.is_empty());

    let found = grep
        .search_phrase_or_question(QUESTION, GrepOptions::default())
        .await
        .unwrap();
    assert_eq!(found.matched_by, MatchedBy::Question);
    assert_eq!(found.result.chunks.len(), 1);
}

#[test]
fn help_describes_exact() {
    for flag in ["-h", "--help"] {
        let output = grep_command().arg(flag).output().unwrap();
        let help = text(&output.stdout);
        assert!(help.contains("--exact"), "{help}");
        assert!(
            help.contains("Match the query only as one phrase"),
            "{help}"
        );
    }
}
