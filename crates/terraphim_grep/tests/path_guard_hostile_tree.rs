//! Exercise the path guard and code search against the host filesystem.

use terraphim_grep::{GrepOptions, Haystack, HybridSearcher, reject_hostile_tree};
use terraphim_types::Thesaurus;

#[cfg(unix)]
fn invalid_name_fixture(root: &std::path::Path) -> (std::path::PathBuf, &'static str) {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let ignored = root.join("target/debug");
    std::fs::create_dir_all(&ignored).unwrap();
    let name = OsStr::from_bytes(b"entry-\xff");
    match std::fs::write(ignored.join(name), b"x") {
        Ok(()) => {
            assert_eq!(reject_hostile_tree(root), Ok(()));
            let src = root.join("src");
            std::fs::create_dir(&src).unwrap();
            std::fs::rename(ignored.join(name), src.join(name)).unwrap();
            (root.to_owned(), "not valid UTF-8")
        }
        // Darwin reports EILSEQ (92) when APFS refuses the directory entry.
        // The guard still validates an explicitly requested invalid root;
        // code search first checks its filesystem metadata.
        #[cfg(target_os = "macos")]
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => {
            (ignored.join(name), "Cannot inspect search path")
        }
        Err(error) => panic!("could not prepare the filesystem fixture: {error}"),
    }
}

#[test]
#[cfg(unix)]
fn invalid_name_is_refused_by_the_path_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, _) = invalid_name_fixture(tmp.path());
    let error = reject_hostile_tree(&root)
        .expect_err("the guard must refuse an invalid entry or root name");
    assert!(error.contains("not valid UTF-8"), "{error}");
    assert!(
        error.contains("\\xFF") || error.contains("\\xff"),
        "{error}"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn invalid_name_is_refused_by_code_search() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, expected_error) = invalid_name_fixture(tmp.path());
    let searcher = HybridSearcher::new("Guard Test".to_string(), Thesaurus::new("empty".into()))
        .expect("HybridSearcher builds from an empty thesaurus")
        .with_search_path(root);

    let error = searcher
        .search(
            "needle",
            &GrepOptions {
                haystack: Haystack::Code,
                max_results: 5,
                ..GrepOptions::default()
            },
        )
        .await
        .expect_err("search must refuse the invalid name");

    assert!(error.contains(expected_error), "{error}");
    assert!(
        error.contains(tmp.path().to_string_lossy().as_ref()),
        "{error}"
    );
}

/// Files at or above fff-search's mmap threshold are exactly the ones the
/// zero-file budget diverts, so the needle must live in one.
///
/// `MMAP_THRESHOLD` is 16 KiB on aarch64 and 4 KiB elsewhere, and
/// `get_cached_content` returns `None` for anything smaller *before* it consults
/// the budget. A small file would therefore take the slow path with or without
/// the fix, and a control built on one proves nothing. 64 KiB clears both
/// thresholds and stays far below the 10 MiB `max_file_size`.
const OVER_MMAP_THRESHOLD: usize = 64 * 1024;

/// Control: an ordinary tree of valid ASCII names still greps normally, and
/// files large enough to have been mmapped still match.
///
/// This is the arm that catches the trap in the UF-039 remedy. Zeroing
/// `max_file_size` -- or using `ContentCacheBudget::zero()` -- would also close
/// `get_content_for_search`'s slow path, so grep would return no matches at all
/// and the mmap fix would look like it worked.
///
/// The large file is what makes the control meaningful. Its path through
/// fff-search is: `size >= MMAP_THRESHOLD`, so the threshold guard does not
/// bail; then `cached_count >= max_files` with `0 >= 0`, so `get_cached_content`
/// returns `None` without mapping; then the slow path reads it into an owned
/// buffer because `size <= max_file_size`; and the needle still matches. That is
/// precisely the behaviour #293 claims, and it is the assertion that would go
/// red for the right reason under a budget that also closed the slow path.
#[tokio::test]
async fn plain_tree_still_greps() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let nested = tmp.path().join("a".repeat(250)).join("b".repeat(250));
    std::fs::create_dir_all(&nested).expect("create control tree");

    // Small file: exercises the threshold guard's early return.
    std::fs::write(
        nested.join("payload.rs"),
        "fn guard_control_needle() { /* found */ }\n",
    )
    .expect("write small payload");

    // Large file: the geometry that used to be mmapped.
    let filler = "// padding so this file clears the mmap threshold\n";
    let mut big = String::with_capacity(OVER_MMAP_THRESHOLD + 128);
    while big.len() < OVER_MMAP_THRESHOLD {
        big.push_str(filler);
    }
    big.push_str("fn guard_control_needle_large() { /* found */ }\n");
    let big_path = nested.join("big_payload.rs");
    std::fs::write(&big_path, &big).expect("write large payload");
    assert!(
        std::fs::metadata(&big_path)
            .expect("stat large payload")
            .len()
            >= OVER_MMAP_THRESHOLD as u64,
        "the large payload must clear fff-search's mmap threshold for this control to mean anything"
    );

    assert!(
        reject_hostile_tree(tmp.path()).is_ok(),
        "a tree of valid ASCII names well inside the buffer must be accepted"
    );

    let searcher = HybridSearcher::new("Guard Test".to_string(), Thesaurus::new("empty".into()))
        .expect("HybridSearcher builds from an empty thesaurus")
        .with_search_path(tmp.path().to_path_buf());

    let results = searcher
        .search(
            "guard_control_needle",
            &GrepOptions {
                haystack: Haystack::Code,
                max_results: 50,
                ..GrepOptions::default()
            },
        )
        .await
        .expect("search over an ordinary tree must succeed");

    assert!(
        results
            .code_results
            .iter()
            .any(|c| c.content.contains("guard_control_needle()")),
        "grep must still return the match in the small file; a zero-file cache \
         budget must not close the slow read path. Got {} results: {:?}",
        results.code_results.len(),
        results.code_results,
    );

    assert!(
        results
            .code_results
            .iter()
            .any(|c| c.content.contains("guard_control_needle_large()")),
        "grep must still return the match in a file at or above fff-search's mmap \
         threshold -- that is the geometry the zero-file budget diverts to the slow \
         path, so this is the assertion #293 actually rests on. Got {} results: {:?}",
        results.code_results.len(),
        results.code_results,
    );
}

#[cfg(unix)]
fn run_binary(query: &str, options: &[&str], path: &std::path::Path) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_terraphim-grep"))
        .arg(query)
        .args(options)
        .arg("--paths")
        .arg(path)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("OLLAMA_BASE_URL")
        .output()
        .expect("failed to run terraphim-grep")
}

#[cfg(unix)]
fn assert_refused(output: &std::process::Output, expected_error: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(stderr.contains(expected_error), "{stderr}");
}

#[test]
#[cfg(unix)]
fn invalid_name_is_refused_by_file_name_search() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, expected_error) = invalid_name_fixture(tmp.path());
    // A root that does not exist fails earlier here than in a content search.
    let expected_error = match expected_error {
        "Cannot inspect search path" => "Cannot resolve search path",
        other => other,
    };

    assert_refused(&run_binary("entry", &["--files"], &root), expected_error);
}

#[test]
#[cfg(unix)]
fn a_selected_file_with_an_invalid_name_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, expected_error) = invalid_name_fixture(tmp.path());
    // Where the host allows the name, select the file and not its folder.
    let file = match std::fs::read_dir(root.join("src")) {
        Ok(mut entries) => entries.next().unwrap().unwrap().path(),
        Err(_) => root,
    };

    let output = run_binary("x", &["--search-only", "--haystack", "all"], &file);

    assert_refused(&output, expected_error);
}
