//! The folder mode shared with the agent and Desktop must return actual passages.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::tempdir;
use terraphim_grep::{FolderSearchArgumentError, search_folder, search_folder_source};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_terraphim-grep"))
        .arg("--folder")
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn searches_literal_visible_notes_and_text_in_stable_order_and_reports_exact_cap() {
    let tmp = tempdir().unwrap();
    let notes = tmp.path().join("notes");
    fs::create_dir_all(notes.join("meeting")).unwrap();
    let phrase = " RÉSUMÉ [v2]. ";
    fs::write(
        notes.join("meeting/board.MDOWN"),
        format!("{phrase}\r\n<!-- {phrase} -->\r\n{phrase}\r\n"),
    )
    .unwrap();
    fs::write(notes.join("agenda.txt"), "résumé [v2]. approved").unwrap();
    fs::write(tmp.path().join("outside.txt"), phrase).unwrap();
    fs::write(notes.join("binary.rs"), phrase).unwrap();
    fs::write(notes.join(".hidden.md"), phrase).unwrap();
    fs::write(notes.join("private.markdown"), phrase).unwrap();
    fs::write(notes.join(".gitignore"), "private.markdown\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(tmp.path().join("outside.txt"), notes.join("link.md")).unwrap();

    let exact = run(&notes, &["--json", "-n", "3", "--", " Résumé [v2]. "]);
    assert!(
        exact.status.success(),
        "{}",
        String::from_utf8_lossy(&exact.stderr)
    );
    let page: Value = serde_json::from_slice(&exact.stdout).unwrap();
    assert_eq!(page["partial"], false);
    let chunks = page["chunks"].as_array().unwrap();
    assert_eq!(chunks.len(), 3);
    assert_eq!(
        (
            chunks[0]["source"].as_str(),
            chunks[0]["line_start"].as_u64()
        ),
        (Some("agenda.txt"), Some(1))
    );
    assert_eq!(chunks[1]["source"], "meeting/board.MDOWN");
    assert_eq!(chunks[1]["content"], phrase);
    assert_eq!(chunks[1]["line_start"], 1);
    assert_eq!(chunks[2]["line_start"], 3);
    assert_eq!(chunks[2]["line_end"], 3);

    let limited = search_folder(&notes, "résumé", 2).unwrap();
    assert!(limited.partial);
    assert_eq!(limited.chunks.len(), 2);

    let select = run(
        &notes,
        &["--source", "meeting/board.MDOWN", "-n", "2", "--", "résumé"],
    );
    assert!(select.status.success());
    assert_eq!(
        String::from_utf8(select.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            format!("meeting/board.MDOWN:1: {phrase}"),
            format!("meeting/board.MDOWN:3: {phrase}"),
        ]
    );
    assert!(search_folder_source(&notes, Path::new(".hidden.md"), "résumé", 2).is_err());
    assert!(search_folder_source(&notes, Path::new("agenda.txt/child.md"), "résumé", 2).is_err());
    let escape =
        search_folder_source(&notes, Path::new("../outside.txt"), "résumé", 2).unwrap_err();
    assert!(escape.is::<FolderSearchArgumentError>());
}

#[test]
fn empty_differs_from_invalid_unreadable_and_missing() {
    let tmp = tempdir().unwrap();
    let empty = run(tmp.path(), &["--json", "--", "absent"]);
    assert!(empty.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&empty.stdout).unwrap(),
        serde_json::json!({"partial": false, "chunks":[]})
    );
    let human = run(tmp.path(), &["--", "absent"]);
    assert!(human.status.success());
    assert_eq!(
        String::from_utf8(human.stdout).unwrap().trim(),
        "No matching passages."
    );
    for query in [" ", "a\nb", &"a".repeat(513)] {
        assert!(
            search_folder(tmp.path(), query, 1)
                .unwrap_err()
                .is::<FolderSearchArgumentError>()
        );
    }
    assert!(
        search_folder(tmp.path(), "valid query", 0)
            .unwrap_err()
            .is::<FolderSearchArgumentError>()
    );
    assert!(
        !run(&tmp.path().join("missing"), &["--json", "--", "absent"])
            .status
            .success()
    );

    fs::write(tmp.path().join("unreadable.md"), [0xff, 0xfe]).unwrap();
    let unreadable = run(tmp.path(), &["--json", "--", "absent"]);
    assert!(!unreadable.status.success());
    assert!(String::from_utf8_lossy(&unreadable.stderr).contains("unreadable.md"));
}

#[test]
fn planned_tasks_keep_their_visible_line_and_comments_stay_private_on_reopen() {
    let tmp = tempdir().unwrap();
    let note = "agenda.md";
    let source = "\
<!-- terraphim:block-id:standalone_private -->
- [ ] <!-- terraphim:block-id:01H_PRIVATE-7 --> Book the review
> 1. [x] <!-- terraphim:block-id:completed_private --> Sent review
<!-- Ordinary private metadata starts
- [ ] hidden review
nested <!-- terraphim:block-id:nested_private -->
still hidden review
-->
- [ ] <!-- terraphim:block-id:invalid id --> suppress this review
- [ ] <!-- terraphim:block-id:valid --> suppress <!-- private --> review
- [ ] Keep this review
";
    fs::write(tmp.path().join(note), source).unwrap();
    let result = search_folder(tmp.path(), "review", 10).unwrap();
    let visible: Vec<_> = result
        .chunks
        .iter()
        .map(|c| (c.line_start.unwrap(), c.content.as_str()))
        .collect();
    assert_eq!(
        visible,
        [
            (2, "- [ ] Book the review"),
            (3, "> 1. [x] Sent review"),
            (11, "- [ ] Keep this review")
        ]
    );
    let reopened = search_folder_source(tmp.path(), Path::new(note), "BOOK THE REVIEW", 1).unwrap();
    assert_eq!(reopened.chunks[0].content, "- [ ] Book the review");
    assert_eq!(reopened.chunks[0].line_end, Some(2));
    for protected in ["private", "block-id", "hidden", "invalid", "suppress"] {
        assert!(
            search_folder(tmp.path(), protected, 10)
                .unwrap()
                .chunks
                .is_empty()
        );
    }
}
