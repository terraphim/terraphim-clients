//! Complete and reproducible results (terraphim-clients#676, #678).
//!
//! A search must return the same chunks for the same content whatever the
//! modification times and the git state are, it must say when `-n` left
//! matches out, and it must not read the git status of the enclosing
//! repository.
//!
//! Spawns the compiled binary via `CARGO_BIN_EXE_terraphim-grep`.

use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

/// Logged by fff-search each time it takes the path that reads the git status.
const GIT_STATUS_SCAN_MARKER: &str = "Starting filesystem walk and git status";

/// The binary without the roles, thesauri and keys of the user who runs the
/// tests, all of which can change the order of the results.
fn grep_command(log: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_terraphim-grep"));
    command
        .current_dir(std::env::temp_dir())
        .env("RUST_LOG", log)
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .env_remove("TERRAPHIM_CONFIG")
        .env_remove("OPENROUTER_API_KEY");
    command
}

fn grep_with_log(log: &str, root: &Path, args: &[&str]) -> Output {
    grep_command(log)
        .args(args)
        .arg("--paths")
        .arg(root)
        .output()
        .expect("failed to run terraphim-grep")
}

fn grep(root: &Path, args: &[&str]) -> Output {
    grep_with_log("error", root, args)
}

fn json(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "expected JSON ({error})\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn search_json(root: &Path, query: &str, extra: &[&str]) -> serde_json::Value {
    let mut args = vec!["--search-only", "--json", query];
    args.extend(extra);
    json(&grep(root, &args))
}

fn locations(result: &serde_json::Value) -> Vec<(String, u64)> {
    result["chunks"]
        .as_array()
        .expect("chunks array")
        .iter()
        .map(|chunk| {
            (
                chunk["source"].as_str().unwrap().to_string(),
                chunk["line_start"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn write(path: &Path, content: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn set_age(path: &Path, seconds: u64) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(seconds))
        .unwrap();
}

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("failed to run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn matching_lines(count: usize) -> String {
    (1..=count).map(|n| format!("needle {n}\n")).collect()
}

#[test]
fn one_file_returns_as_many_matches_as_the_limit_allows() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("service.rs");
    write(&file, matching_lines(329));

    for path in [root.path(), file.as_path()] {
        let result = search_json(path, "needle", &["-n", "5000"]);
        let lines: Vec<u64> = locations(&result).iter().map(|(_, line)| *line).collect();
        assert_eq!(lines, (1..=329).collect::<Vec<u64>>(), "{path:?}");
        assert_eq!(result["truncated"], false, "{path:?}");
        assert_eq!(result["matches_found"], 329, "{path:?}");
        assert_eq!(result["matches_found_is_lower_bound"], false, "{path:?}");
    }
}

#[test]
fn modification_times_do_not_change_the_chunks() {
    let root = tempfile::tempdir().unwrap();
    let mut files = Vec::new();
    for n in 0..60 {
        let extension = if n % 2 == 0 { "rs" } else { "md" };
        let path = root.path().join(format!("d{}/f{n:02}.{extension}", n % 7));
        write(&path, matching_lines(10));
        files.push(path);
    }

    let run = |context: &str| {
        let result = search_json(root.path(), "needle", &["-n", "105", "-C", context]);
        (
            serde_json::to_string(&result["chunks"]).unwrap(),
            locations(&result),
        )
    };
    for context in ["0", "2"] {
        for (age, file) in files.iter().enumerate() {
            set_age(file, 1000 + 60 * age as u64);
        }
        let (forward, order) = run(context);
        for (age, file) in files.iter().rev().enumerate() {
            set_age(file, 1000 + 60 * age as u64);
        }
        let (reversed, _) = run(context);

        assert_eq!(forward, reversed, "-C {context}");
        assert_eq!(order.len(), 105, "-C {context}");
        assert!(
            order.is_sorted(),
            "-C {context}: equal scores order by path, then line: {order:?}"
        );
    }
}

#[test]
fn json_reports_whether_matches_were_left_out() {
    let root = tempfile::tempdir().unwrap();
    for name in ["a.rs", "b.rs", "c.md"] {
        write(&root.path().join(name), matching_lines(4));
    }

    let cut = search_json(root.path(), "needle", &["-n", "5"]);
    assert_eq!(cut["chunks"].as_array().unwrap().len(), 5);
    assert_eq!(cut["truncated"], true);
    assert_eq!(cut["matches_found"], 12);
    assert_eq!(cut["matches_found_is_lower_bound"], false);

    // Exactly as many matches as the limit is not a cut.
    let exact = search_json(root.path(), "needle", &["-n", "12"]);
    assert_eq!(exact["chunks"].as_array().unwrap().len(), 12);
    assert_eq!(exact["truncated"], false);
    assert_eq!(exact["matches_found"], 12);
    assert_eq!(exact["matches_found_is_lower_bound"], false);

    let none = search_json(root.path(), "absent_everywhere", &[]);
    assert_eq!(none["truncated"], false);
    assert_eq!(none["matches_found"], 0);
}

#[test]
fn text_output_reports_a_cut_on_stderr_only() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("a.rs"), matching_lines(12));

    let cut = grep(root.path(), &["--search-only", "needle", "-n", "5"]);
    assert_eq!(
        String::from_utf8_lossy(&cut.stderr),
        "5 of 12 matching lines shown. Use -n to see more.\n"
    );
    assert!(!String::from_utf8_lossy(&cut.stdout).contains("matching lines shown"));

    let uncut = grep(root.path(), &["--search-only", "needle", "-n", "12"]);
    assert_eq!(String::from_utf8_lossy(&uncut.stderr), "");
}

/// Enough files that the search stops before it has read them all: the count
/// is then a lower bound and says so, and the chunks are still the first ones
/// in path order.
#[test]
fn a_search_that_stops_early_reports_a_lower_bound() {
    let root = tempfile::tempdir().unwrap();
    for n in 0..3000 {
        write(&root.path().join(format!("f{n:04}.rs")), matching_lines(2));
    }

    let cut = search_json(root.path(), "needle", &["-n", "3"]);
    assert_eq!(
        locations(&cut),
        [
            ("f0000.rs".to_string(), 1),
            ("f0000.rs".to_string(), 2),
            ("f0001.rs".to_string(), 1)
        ]
    );
    assert_eq!(cut["truncated"], true);
    assert_eq!(cut["matches_found_is_lower_bound"], true);
    let found = cut["matches_found"].as_u64().unwrap();
    assert!((4..6000).contains(&found), "{found}");

    let text = grep(root.path(), &["--search-only", "needle", "-n", "3"]);
    assert_eq!(
        String::from_utf8_lossy(&text.stderr),
        format!("3 of at least {found} matching lines shown. Use -n to see more.\n")
    );

    let all = search_json(root.path(), "needle", &["-n", "6000"]);
    assert_eq!(all["chunks"].as_array().unwrap().len(), 6000);
    assert_eq!(all["truncated"], false);
    assert_eq!(all["matches_found"], 6000);
    assert_eq!(all["matches_found_is_lower_bound"], false);
    assert!(locations(&all).is_sorted());
}

/// The count per file is exact up to and including its limit, which is one
/// more than `-n` here. The line after it is what makes the count a lower bound,
/// and it does not change the number that is reported.
#[test]
fn the_count_per_file_is_a_lower_bound_only_beyond_its_limit() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("a.rs");

    for (lines, found, is_lower_bound) in [
        (999, 999, false),
        (1000, 1000, false),
        (1001, 1000, true),
        (1002, 1000, true),
    ] {
        write(&file, matching_lines(lines));
        for path in [root.path(), file.as_path()] {
            let case = format!("{lines} lines in {path:?}");
            let result = search_json(path, "needle", &["-n", "999"]);
            assert_eq!(result["chunks"].as_array().unwrap().len(), 999, "{case}");
            assert_eq!(result["matches_found"], found, "{case}");
            assert_eq!(
                result["matches_found_is_lower_bound"], is_lower_bound,
                "{case}"
            );
            assert_eq!(result["truncated"], found > 999, "{case}");

            let text = grep(path, &["--search-only", "needle", "-n", "999"]);
            let at_least = if is_lower_bound { "at least " } else { "" };
            let expected = if found > 999 {
                format!("999 of {at_least}{found} matching lines shown. Use -n to see more.\n")
            } else {
                String::new()
            };
            assert_eq!(String::from_utf8_lossy(&text.stderr), expected, "{case}");
        }
    }
}

/// `École` is matched case-sensitively and `judgment` is not, so each has its
/// own search. Neither search reaches its limit, whatever they add up to.
#[test]
fn two_complete_searches_of_one_file_give_an_exact_count() {
    let root = tempfile::tempdir().unwrap();
    let thesaurus = root.path().join("thesaurus.json");
    write(
        &thesaurus,
        r#"{"name":"test","data":{"judgment":{"id":1,"nterm":"École"}}}"#,
    );
    let file = root.path().join("corpus/a.md");
    write(&file, "a judgment\nune École\n".repeat(3000));

    let args = ["-n", "3", "--thesaurus", thesaurus.to_str().unwrap()];
    let result = search_json(&file, "judgment", &args);
    assert_eq!(result["matches_found"], 6000);
    assert_eq!(result["matches_found_is_lower_bound"], false);
}

/// A search takes 512 files in its first step and 1024 in the second. When
/// that covers the last file, the count is exact even if the limit is passed.
#[test]
fn a_search_that_ends_at_its_last_step_reports_an_exact_count() {
    for (files, limit, found, is_lower_bound) in [
        (511, "3", 1022, false),
        (512, "3", 1024, false),
        (513, "3", 1024, true),
        (1535, "1024", 3070, false),
        (1536, "1024", 3072, false),
        (1537, "1024", 3072, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        for n in 0..files {
            write(&root.path().join(format!("f{n:04}.rs")), matching_lines(2));
        }
        let result = search_json(root.path(), "needle", &["-n", limit]);
        assert_eq!(result["truncated"], true, "{files} files");
        assert_eq!(result["matches_found"], found, "{files} files");
        assert_eq!(
            result["matches_found_is_lower_bound"], is_lower_bound,
            "{files} files"
        );
    }
}

/// A `\n` in the query matches a line break in a single file. The expected
/// chunks are the output of version 3.1.2.
#[test]
fn a_match_over_two_lines_ends_at_its_last_line() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("a.md");
    write(
        &file,
        "zero\nalpha end\nbeta start\nmid\nalpha end\nbeta start\nalpha end\nbeta start\nlast\n",
    );

    for (context, expected) in [
        (
            "0",
            [
                (2, 3, "alpha end\nbeta start"),
                (5, 6, "alpha end\nbeta start"),
                (7, 8, "alpha end\nbeta start"),
            ],
        ),
        (
            "1",
            [
                (1, 3, "zero\nalpha end\nbeta start"),
                (4, 6, "mid\nalpha end\nbeta start"),
                (6, 8, "beta start\nalpha end\nbeta start"),
            ],
        ),
        (
            "2",
            [
                (1, 4, "zero\nalpha end\nbeta start\nmid"),
                (3, 7, "beta start\nmid\nalpha end\nbeta start\nalpha end"),
                (5, 9, "alpha end\nbeta start\nalpha end\nbeta start\nlast"),
            ],
        ),
    ] {
        let result = search_json(&file, r"alpha end\nbeta start", &["-C", context]);
        assert_eq!(result["matched_by"], "phrase", "-C {context}");
        let chunks: Vec<(u64, u64, &str)> = result["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|chunk| {
                (
                    chunk["line_start"].as_u64().unwrap(),
                    chunk["line_end"].as_u64().unwrap(),
                    chunk["content"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(chunks, expected, "-C {context}");
    }
}

/// The cut is decided per root and then again over all roots.
#[test]
fn several_roots_share_one_limit_and_one_order() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("one/b.rs"), matching_lines(3));
    write(&root.path().join("two/a.rs"), matching_lines(3));

    let output = grep_command("error")
        .args(["--search-only", "--json", "needle", "-n", "4", "--paths"])
        .args([root.path().join("one"), root.path().join("two")])
        .output()
        .unwrap();
    let result = json(&output);
    assert_eq!(
        locations(&result),
        [
            ("a.rs".to_string(), 1),
            ("a.rs".to_string(), 2),
            ("a.rs".to_string(), 3),
            ("b.rs".to_string(), 1)
        ]
    );
    assert_eq!(result["truncated"], true);
    assert_eq!(result["matches_found"], 6);
}

/// The knowledge graph ranks more matches than it returns. The report covers
/// all of them, and a line that two names of one concept match counts once.
#[test]
fn a_knowledge_graph_search_ranks_first_and_then_reports_the_cut() {
    let root = tempfile::tempdir().unwrap();
    let thesaurus = root.path().join("thesaurus.json");
    write(
        &thesaurus,
        r#"{"name":"test","data":{"decision":{"id":1,"nterm":"decision"},"judgment":{"id":1,"nterm":"decision"}}}"#,
    );
    let corpus = root.path().join("corpus");
    write(&corpus.join("a.md"), "a judgment\n".repeat(3));
    write(&corpus.join("b.md"), "a judgment\n".repeat(3));
    write(
        &corpus.join("z/decision.md"),
        "a decision\na decision is a judgment\n",
    );
    let search = |limit: &str| {
        let thesaurus = thesaurus.to_str().unwrap();
        let args = ["-n", limit, "--thesaurus", thesaurus];
        search_json(&corpus, "judgment", &args)
    };

    let cut = search("3");
    let sources: Vec<String> = locations(&cut).into_iter().map(|(s, _)| s).collect();
    assert_eq!(sources, ["z/decision.md", "z/decision.md", "a.md"]);
    assert_eq!(cut["truncated"], true);
    assert_eq!(cut["matches_found"], 8);
    assert_eq!(cut["matches_found_is_lower_bound"], false);

    let all = search("8");
    assert_eq!(all["truncated"], false);
    let equal_scores = &locations(&all)[2..];
    let expected: Vec<(String, u64)> = ["a.md", "b.md"]
        .iter()
        .flat_map(|file| (1..=3).map(|line| (file.to_string(), line)))
        .collect();
    assert_eq!(equal_scores, expected);
}

/// Context is joined to the lines that are kept, with the text fff-search
/// gives: no line terminators, long lines cut at 512 bytes on a character.
#[test]
fn context_lines_are_complete_at_every_edge() {
    let root = tempfile::tempdir().unwrap();
    let long = "\u{e9}".repeat(400);
    write(
        &root.path().join("a.rs"),
        format!("needle first\r\n{long}\r\n\r\nplain\r\nneedle last"),
    );

    let result = search_json(root.path(), "needle", &["-C", "2"]);
    let chunks = result["chunks"].as_array().unwrap();
    let cut = "\u{e9}".repeat(256);
    assert_eq!(chunks.len(), 2, "{result}");
    assert_eq!(chunks[0]["content"], format!("needle first\n{cut}\n"));
    assert_eq!(chunks[0]["line_start"], 1);
    assert_eq!(chunks[0]["line_end"], 3);
    assert_eq!(chunks[1]["content"], "\nplain\nneedle last");
    assert_eq!(chunks[1]["line_start"], 3);
    assert_eq!(chunks[1]["line_end"], 5);
}

/// Two matches whose context covers the same lines give one chunk. The limit
/// counts chunks, so such a pair must not use up two places.
#[test]
fn identical_context_chunks_do_not_use_up_the_limit() {
    let root = tempfile::tempdir().unwrap();
    for name in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        write(&root.path().join(name), matching_lines(2));
    }

    let result = search_json(root.path(), "needle", &["-C", "5", "-n", "3"]);
    let sources: Vec<String> = locations(&result).into_iter().map(|(s, _)| s).collect();
    assert_eq!(sources, ["a.rs", "b.rs", "c.rs"]);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["matches_found"], 8);

    let whole = search_json(root.path(), "needle", &["-C", "5", "-n", "4"]);
    assert_eq!(whole["chunks"].as_array().unwrap().len(), 4);
    assert_eq!(whole["truncated"], false);
}

/// A NUL byte does not hide a file with a text extension from a folder search.
#[test]
fn a_nul_byte_does_not_hide_a_text_file() {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("log.txt"), b"head \0 tail\nneedle here\n");

    let result = search_json(root.path(), "needle", &[]);
    assert_eq!(locations(&result), [("log.txt".to_string(), 2)]);
}

fn repository_with_untracked_files() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet"]);
    let untracked = repo.path().join("untracked");
    std::fs::create_dir(&untracked).unwrap();
    for n in 0..5000 {
        std::fs::write(untracked.join(format!("u{n}.txt")), "needle\n").unwrap();
    }
    write(&repo.path().join("small/note.txt"), "needle\n");
    repo
}

/// #678: the search folder is small, the repository around it is not.
#[test]
fn a_search_does_not_read_the_git_status_of_the_repository() {
    let repo = repository_with_untracked_files();
    let small = repo.path().join("small");

    for args in [
        &["--search-only", "--json", "needle"][..],
        &["--files", "--json", "note"][..],
    ] {
        let output = grep_with_log("debug", &small, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
        assert!(
            !stderr.contains(GIT_STATUS_SCAN_MARKER),
            "{args:?}: {stderr}"
        );
    }

    // Control: the marker is live. A git constraint needs the status, and only
    // file name queries have one: content queries read `git:` as text.
    let output = grep_with_log(
        "debug",
        &small,
        &["--files", "--json", "git:untracked note"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains(GIT_STATUS_SCAN_MARKER), "{stderr}");
}

#[test]
fn a_git_status_constraint_selects_file_names_by_status() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet"]);
    for name in ["note-clean.rs", "note-changed.rs"] {
        write(&repo.path().join(name), "needle\n");
    }
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "--quiet", "-m", "first"]);
    write(&repo.path().join("note-changed.rs"), "needle again\n");
    write(&repo.path().join("note-new.rs"), "needle\n");

    let names = |query: &str| {
        let mut names = file_names(repo.path(), query, "50");
        names.sort();
        names
    };
    assert_eq!(
        names("git:modified note"),
        ["note-changed.rs", "note-new.rs"]
    );
    assert_eq!(names("git:untracked note"), ["note-new.rs"]);
    assert_eq!(names("!git:modified note"), ["note-clean.rs"]);
}

fn file_names(root: &Path, query: &str, limit: &str) -> Vec<String> {
    let result = json(&grep(root, &["--files", "--json", query, "-n", limit]));
    let root = root.canonicalize().unwrap();
    result
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            Path::new(entry["path"].as_str().unwrap())
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

/// Neither an uncommitted change nor a recent commit moves a file name up.
#[test]
fn file_names_order_by_score_then_path_whatever_the_git_state() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet"]);
    let names = ["a/note.md", "b/note.md", "c/note.md"];
    for name in names {
        write(&repo.path().join(name), "text\n");
    }
    git(repo.path(), &["add", "a", "b"]);
    git(repo.path(), &["commit", "--quiet", "-m", "first"]);
    git(repo.path(), &["add", "c"]);
    git(repo.path(), &["commit", "--quiet", "-m", "second"]);
    write(&repo.path().join("b/note.md"), "changed text\n");
    write(&repo.path().join("c/note.md"), "changed text\n");

    assert_eq!(file_names(repo.path(), "note", "50"), names);
    // The status selects files here, but still does not rank them.
    git(repo.path(), &["add", "b"]);
    assert_eq!(file_names(repo.path(), "!git:untracked note", "50"), names);
}

#[test]
fn file_names_are_found_in_a_folder_of_any_size() {
    let root = tempfile::tempdir().unwrap();
    let mut expected = Vec::new();
    for n in 0..2500 {
        let name = format!("entry{n:04}.txt");
        write(&root.path().join(&name), "text\n");
        expected.push(name);
    }

    let mut found = file_names(root.path(), "entry", "5000");
    found.sort();
    assert_eq!(found, expected);
}
