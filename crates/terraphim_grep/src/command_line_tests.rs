//! The decision "search or update" over an argument list (terraphim-clients#677).

use std::ffi::OsString;

use clap::error::ErrorKind;

use super::*;

const RESERVED: [&str; 3] = ["update", "check-update", "help"];

fn decide_on(args: &[&str]) -> Result<Action, clap::Error> {
    decide(
        std::iter::once("terraphim-grep")
            .chain(args.iter().copied())
            .map(OsString::from),
    )
}

fn searched_query(args: &[&str]) -> Option<String> {
    match decide_on(args) {
        Ok(Action::Search(parsed)) => parsed.query,
        other => panic!("{args:?} must search, got {other:?}"),
    }
}

#[test]
fn bare_update_updates() {
    assert!(matches!(
        decide_on(&["update"]),
        Ok(Action::Update(Command::Update))
    ));
}

#[test]
fn bare_check_update_checks() {
    assert!(matches!(
        decide_on(&["check-update"]),
        Ok(Action::Update(Command::CheckUpdate))
    ));
}

#[test]
fn bare_help_asks_for_the_help_text() {
    let error = decide_on(&["help"]).expect_err("help is not a search");
    assert_eq!(error.kind(), ErrorKind::DisplayHelp);
}

#[test]
fn flags_do_the_same_as_the_bare_forms() {
    assert!(matches!(
        decide_on(&["--self-update"]),
        Ok(Action::Update(Command::Update))
    ));
    assert!(matches!(
        decide_on(&["--check-update"]),
        Ok(Action::Update(Command::CheckUpdate))
    ));
}

#[test]
fn a_reserved_word_beside_any_argument_is_the_query() {
    for word in RESERVED {
        for args in [
            &[word, "--search-only", "--paths", "dir"][..],
            &["--search-only", word, "--paths", "dir"],
            &["--paths", "dir", "--search-only", word],
            &["-n", "5", word],
            &[word, "-n", "5"],
            &["--json", word],
            &["--", word],
        ] {
            assert_eq!(searched_query(args).as_deref(), Some(word), "{args:?}");
        }
    }
}

#[test]
fn a_reserved_word_as_an_option_value_stays_a_value() {
    for word in RESERVED {
        assert_eq!(
            searched_query(&["zebra", "--role", word]).as_deref(),
            Some("zebra")
        );
    }
}

#[test]
fn update_flags_stand_alone() {
    for flag in ["--self-update", "--check-update"] {
        for other in [
            &["zebra"][..],
            &["-C", "1"],
            &["-n", "5"],
            &["-H", "code"],
            &["--force-rlm"],
            &["--answer"],
            &["--search-only"],
            &["--folder", "dir"],
            &["--folder", "dir", "--source", "file"],
            &["--json"],
            &["--paths", "dir"],
            &["--files"],
            &["--role", "name"],
            &["--thesaurus", "file"],
            &["--role-config", "file"],
            &["--kg-path", "dir"],
        ] {
            let args: Vec<&str> = std::iter::once(flag).chain(other.iter().copied()).collect();
            let error = decide_on(&args).expect_err("must conflict");
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{args:?}");
        }
    }
    let error = decide_on(&["--self-update", "--check-update"]).expect_err("must conflict");
    assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
}

#[test]
fn a_word_after_paths_is_a_path_reserved_or_not() {
    for word in RESERVED.into_iter().chain(["zebra"]) {
        match decide_on(&["--paths", "dir", word]) {
            Ok(Action::Search(parsed)) => {
                assert_eq!(parsed.query, None, "{word}");
                assert_eq!(parsed.paths, [PathBuf::from("dir"), PathBuf::from(word)]);
            }
            other => panic!("{word} must search, got {other:?}"),
        }
    }
}
