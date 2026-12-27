//! The files a folder search covers, listed without reading the git status.
//!
//! `FilePicker::collect_files` in fff-search 0.11.0 always runs a full
//! `git status` of the enclosing repository and then ranks files by recent
//! commits, and it has no option to stop either. On a host whose home folder
//! is a repository that made a search of 188 small files take 25 seconds
//! (terraphim-clients#678). This module walks the folder with the same
//! `ignore` crate and the same settings as fff-search
//! (`src/walk/ripgrep.rs`), so the listing is the same, and hands the files to
//! pickers itself.

use std::path::{Path, PathBuf};

use fff_search::{FFFMode, FilePicker, FilePickerOptions};
use ignore::overrides::{Override, OverrideBuilder};
use ignore::{WalkBuilder, WalkState};

/// Directories fff-search leaves out when the folder is not in a git
/// repository: its `IGNORED_DIRS` (`src/ignore.rs`), which is not public.
const IGNORED_DIRS_OUTSIDE_GIT: &[&str] = &[
    "node_modules",
    "__pycache__",
    "venv",
    ".venv",
    "target/debug",
    "target/release",
    "target/rust-analyzer",
    "target/criterion",
    "go/pkg/mod",
    ".cargo/registry",
    ".rustup/toolchains",
    ".gradle/caches",
    ".m2/repository",
    ".npm/_cacache",
    ".pub-cache",
    #[cfg(not(target_os = "windows"))]
    ".local/state",
    #[cfg(target_os = "macos")]
    "Library/Application Support",
    #[cfg(target_os = "macos")]
    "Library/Caches",
    #[cfg(target_os = "macos")]
    "Library/Containers",
    #[cfg(target_os = "macos")]
    "Library/Group Containers",
    #[cfg(target_os = "macos")]
    "Library/pnpm",
    #[cfg(target_os = "macos")]
    "Library/Metadata",
    #[cfg(target_os = "macos")]
    "Library/Developer/CoreSimulator",
    #[cfg(target_os = "macos")]
    "Library/Android",
    #[cfg(target_os = "macos")]
    "Library/Logs",
    #[cfg(target_os = "macos")]
    "Library/Daemon Containers",
    #[cfg(target_os = "macos")]
    "Library/Trial",
    #[cfg(target_os = "macos")]
    "Library/Preferences",
    #[cfg(target_os = "macos")]
    "Library/Messages",
    #[cfg(target_os = "macos")]
    "Library/IdentityServices",
    #[cfg(target_os = "windows")]
    "bin/Debug",
    #[cfg(target_os = "windows")]
    "bin/Release",
    #[cfg(target_os = "windows")]
    "Program Files",
    #[cfg(target_os = "windows")]
    "Program Files (x86)",
    #[cfg(target_os = "windows")]
    "AppData/Local",
    #[cfg(target_os = "windows")]
    "AppData/Roaming",
];

/// The most files one picker built by [`picker_over`] can hold.
pub(crate) const PICKER_CAPACITY: usize = fff_search::constants::MAX_OVERFLOW_FILES;

/// A file under the search folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListedFile {
    /// Path relative to the search folder, with `/` separators.
    pub(crate) relative: String,
    pub(crate) size: u64,
    /// Judged by the file extension alone, as `collect_files` does.
    pub(crate) is_binary: bool,
}

/// A search root that `reject_hostile_tree` has accepted. Pickers open only for
/// this type, so no search can leave the check out (UF-040 / #296).
pub(crate) struct CheckedRoot(PathBuf);

impl CheckedRoot {
    pub(crate) fn folder(folder: &Path) -> Result<Self, String> {
        crate::path_guard::reject_hostile_tree(folder)?;
        Ok(Self(folder.to_path_buf()))
    }

    /// The folder of one selected file. The other files in it are not checked,
    /// so only that file may be added to the picker.
    pub(crate) fn parent_of_file(file: &Path) -> Result<Self, String> {
        crate::path_guard::reject_hostile_tree(file)?;
        let parent = file.parent().ok_or("Search file has no parent directory")?;
        Ok(Self(parent.to_path_buf()))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

/// A picker for `root` with no files in it yet.
pub(crate) fn empty_picker(root: &CheckedRoot) -> Result<FilePicker, String> {
    FilePicker::new(FilePickerOptions {
        base_path: root.path().to_string_lossy().to_string(),
        mode: FFFMode::Ai,
        watch: false,
        // See `no_mmap_budget` -- UF-039 / #293.
        cache_budget: Some(crate::hybrid_searcher::no_mmap_budget()),
        // Asserted rather than inherited from `FilePickerOptions::default()`
        // so that reasoning about which entries fff-search will index rests
        // on a value this crate states, not on an upstream default that a
        // minor release could change. Refs #293.
        follow_symlinks: false,
        ..FilePickerOptions::default()
    })
    .map_err(|e| format!("FilePicker init failed: {e}"))
}

/// A picker that holds exactly `files`, at most [`PICKER_CAPACITY`] of them.
///
/// `FilePicker::add_new_file` reads every byte of a file it can open, to look
/// for a NUL. That would read each file twice, read files that are too large
/// to search, and drop text files with a NUL that `collect_files` keeps. So the
/// files are added below a base path that cannot exist (a NUL is not valid in a
/// path, so no system call is made), and the real base path and sizes are set
/// afterwards.
pub(crate) fn picker_over(root: &CheckedRoot, files: &[ListedFile]) -> Result<FilePicker, String> {
    let mut picker = empty_picker(root)?;
    let nowhere = Path::new("\0");
    let real_base = std::mem::replace(&mut picker.base_path, nowhere.to_path_buf());
    for (index, file) in files.iter().enumerate() {
        if picker.add_new_file(&nowhere.join(&file.relative)).is_none() {
            return Err(format!("Cannot index file: {}", file.relative));
        }
        if let Some((_, item)) = picker.get_file_mut(index) {
            item.size = file.size;
        }
    }
    picker.base_path = real_base;
    Ok(picker)
}

/// Every file under `base` that a search covers, sorted by path.
///
/// `base` must be absolute, as `FilePicker::base_path` is.
pub(crate) fn list_files(base: &Path) -> Vec<ListedFile> {
    let in_git_repository = is_in_git_repository(base);
    let mut walk = WalkBuilder::new(base);
    walk.hidden(!in_git_repository)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .ignore(true)
        .follow_links(false)
        .threads(0);
    if !in_git_repository && let Some(overrides) = ignored_dirs_outside_git(base) {
        walk.overrides(overrides);
    }

    let (sender, listed) = std::sync::mpsc::channel();
    walk.build_parallel().run(|| {
        let sender = sender.clone();
        Box::new(move |entry| {
            if let Ok(entry) = entry
                && entry.file_type().is_some_and(|kind| kind.is_file())
                && !is_git_file(entry.path())
                && let Ok(relative) = entry.path().strip_prefix(base)
            {
                let relative = relative.to_string_lossy();
                let file = ListedFile {
                    relative: fff_search::path_utils::to_canonical_slashes(&relative).into_owned(),
                    size: entry.metadata().map_or(0, |metadata| metadata.len()),
                    is_binary: fff_search::is_known_binary_extension(entry.path()),
                };
                if sender.send(file).is_err() {
                    return WalkState::Quit;
                }
            }
            WalkState::Continue
        })
    });
    // The receiver ends when the last sender is gone.
    drop(sender);

    let mut files: Vec<ListedFile> = listed.into_iter().collect();
    files.sort_unstable_by(|a, b| a.relative.cmp(&b.relative));
    files
}

/// The walker lists the content of `.git` when hidden files are included.
fn is_git_file(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == ".git")
}

fn ignored_dirs_outside_git(base: &Path) -> Option<Override> {
    let mut builder = OverrideBuilder::new(base);
    for dir in IGNORED_DIRS_OUTSIDE_GIT {
        if let Err(error) = builder.add(&format!("!**/{dir}/")) {
            tracing::warn!("cannot leave out {dir}: {error}");
        }
    }
    builder.build().ok()
}

/// Whether `base` is in the working tree of a git repository. fff-search lists
/// hidden files only there.
///
/// This follows `git_repository_discover` in libgit2, which fff-search uses. It
/// looks at each folder upwards for a `.git` that is a repository, or is a file
/// that points to one, and then at the folder itself. It reads nothing else
/// outside the search folder. One rule is left out: libgit2 also rejects a
/// repository that another user owns, unless `safe.directory` allows it.
fn is_in_git_repository(base: &Path) -> bool {
    let Ok(base) = base.canonicalize() else {
        return false;
    };
    for dir in base.ancestors() {
        let dot_git = dir.join(".git");
        if dot_git.is_file() {
            // A file that points nowhere ends the search, as in libgit2.
            return linked_git_dir(dir, &dot_git)
                .and_then(|git_dir| has_working_tree(&git_dir))
                .unwrap_or(false);
        }
        if let Some(found) = has_working_tree(&dot_git).or_else(|| has_working_tree(dir)) {
            return found;
        }
    }
    false
}

/// The folder that a `.git` file names with its `gitdir:` line.
fn linked_git_dir(dir: &Path, dot_git: &Path) -> Option<std::path::PathBuf> {
    let content = std::fs::read_to_string(dot_git).ok()?;
    Some(dir.join(content.strip_prefix("gitdir:")?.trim()))
}

/// `None` when `git_dir` is not a git directory, otherwise whether the
/// repository has a working tree. A linked worktree has one even when its main
/// repository is bare.
fn has_working_tree(git_dir: &Path) -> Option<bool> {
    let linked_to = std::fs::read_to_string(git_dir.join("commondir")).ok();
    let common_dir = match &linked_to {
        Some(target) => git_dir.join(target.trim()),
        None => git_dir.to_path_buf(),
    };
    let is_git_dir = git_dir.join("HEAD").is_file()
        && common_dir.join("objects").is_dir()
        && common_dir.join("refs").is_dir();
    is_git_dir.then(|| linked_to.is_some() || !is_bare(&common_dir))
}

/// Whether the repository configuration sets `core.bare`.
fn is_bare(git_dir: &Path) -> bool {
    let config = std::fs::read_to_string(git_dir.join("config")).unwrap_or_default();
    let mut in_core = false;
    let mut bare = false;
    for line in config.lines().map(|line| line.trim().to_ascii_lowercase()) {
        if line.starts_with('[') {
            in_core = line.starts_with("[core]");
        } else if in_core {
            let (key, value) = line.split_once('=').unwrap_or((&line, "true"));
            if key.trim() == "bare" {
                bare = matches!(value.trim(), "true" | "yes" | "on" | "1");
            }
        }
    }
    bare
}

#[cfg(test)]
mod tests {
    use super::*;
    use git2::{Repository, Signature};
    use std::path::PathBuf;

    fn write(root: &Path, relative: &str, size: usize) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x".repeat(size)).unwrap();
    }

    /// Commit the named files of the working tree as the first commit.
    fn commit(repository: &Repository, files: &[&str]) {
        let mut index = repository.index().unwrap();
        for file in files {
            index.add_path(Path::new(file)).unwrap();
        }
        index.write().unwrap();
        let tree = repository.find_tree(index.write_tree().unwrap()).unwrap();
        let author = Signature::now("Test", "test@example.invalid").unwrap();
        repository
            .commit(Some("HEAD"), &author, &author, "first", &tree, &[])
            .unwrap();
    }

    /// A tree with every kind of entry the listing decides on.
    fn write_tree(root: &Path) {
        for relative in [
            "top.rs",
            "notes.md",
            "empty.txt",
            "Cargo.lock",
            "image.png",
            "kept.log",
            "noise.log",
            "scratch.tmp",
            "UPPER.PNG",
            ".hidden.rs",
            ".config/settings.toml",
            ".github/workflows/ci.yml",
            "sub/inner.rs",
            "sub/generated/out.rs",
            "sub/deeper/local.rs",
            "sub/deeper/private.rs",
            "sub/yarn.lock",
            "node_modules/pkg/index.js",
            "web/node_modules/pkg/index.js",
            "venv/lib.py",
            "target/debug/build.rs",
            "target/custom/build.rs",
            "home/.cargo/registry/lib.rs",
            "go/pkg/mod/mod.go",
            "\u{43f}\u{440}\u{43e}\u{435}\u{43a}\u{442}/\u{691c}\u{7d22}.rs",
        ] {
            write(root, relative, 10);
        }
        write(root, "empty.txt", 0);
        write(root, "large.rs", 256 * 1024);
        write(root, "nearly_large.rs", 256 * 1024 - 1);
        std::fs::write(root.join(".gitignore"), "*.log\n!kept.log\ngenerated/\n").unwrap();
        std::fs::write(root.join(".ignore"), "*.tmp\n").unwrap();
        std::fs::write(root.join("sub/deeper/.gitignore"), "/private.rs\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(root.join("top.rs"), root.join("link.rs")).unwrap();
            symlink(root.join("sub"), root.join("linked_dir")).unwrap();
            symlink(root.join("missing"), root.join("broken_link")).unwrap();
        }
    }

    fn listed_by_fff_search(base: &Path) -> Vec<ListedFile> {
        let mut picker = empty_picker(&CheckedRoot::folder(base).unwrap()).unwrap();
        picker.collect_files().unwrap();
        let mut files: Vec<ListedFile> = picker
            .get_files()
            .iter()
            .map(|file| ListedFile {
                relative: file.relative_path(&picker),
                size: file.size,
                is_binary: file.is_binary(),
            })
            .collect();
        files.sort_unstable_by(|a, b| a.relative.cmp(&b.relative));
        files
    }

    fn assert_same_listing(base: &Path) -> Vec<String> {
        let ours = list_files(base);
        assert_eq!(ours, listed_by_fff_search(base), "{}", base.display());
        ours.into_iter().map(|file| file.relative).collect()
    }

    fn has(files: &[String], relative: &str) -> bool {
        files.iter().any(|file| file == relative)
    }

    #[test]
    fn listing_outside_a_repository_is_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        write_tree(tmp.path());

        let files = assert_same_listing(tmp.path());

        // The walker applies `.gitignore` files as soon as a folder above holds
        // a `.git` or `.jj`, also an empty one. Some hosts have that in `/tmp`.
        let marker_above = tmp
            .path()
            .ancestors()
            .any(|dir| dir.join(".git").exists() || dir.join(".jj").exists());
        assert_eq!(has(&files, "noise.log"), !marker_above, "{files:?}");
        assert!(!has(&files, ".hidden.rs"), "{files:?}");
        assert!(!has(&files, "node_modules/pkg/index.js"), "{files:?}");
        assert!(!has(&files, "scratch.tmp"), "{files:?}");
        assert_same_listing(&tmp.path().join("sub"));
    }

    /// An empty `.git` above is no repository, so hidden files stay out, but
    /// the walker applies the `.gitignore` files.
    #[test]
    fn listing_below_an_empty_dot_git_is_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        let base = tmp.path().join("tree");
        write_tree(&base);

        let files = assert_same_listing(&base);

        for left_out in ["noise.log", ".hidden.rs", "node_modules/pkg/index.js"] {
            assert!(!has(&files, left_out), "{left_out}: {files:?}");
        }
        assert!(has(&files, "kept.log"), "{files:?}");
    }

    #[test]
    fn listing_inside_a_repository_is_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        write_tree(tmp.path());
        Repository::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join(".git/info/exclude"), "/notes.md\n").unwrap();

        let files = assert_same_listing(tmp.path());
        assert!(has(&files, ".hidden.rs"), "{files:?}");
        assert!(has(&files, "node_modules/pkg/index.js"), "{files:?}");
        assert!(has(&files, "kept.log"), "{files:?}");
        for left_out in ["noise.log", "notes.md", "sub/deeper/private.rs", "link.rs"] {
            assert!(!has(&files, left_out), "{left_out}: {files:?}");
        }

        // The ignore files of parent folders apply to a folder inside.
        let files = assert_same_listing(&tmp.path().join("sub"));
        assert!(has(&files, "inner.rs"), "{files:?}");
        assert!(!has(&files, "generated/out.rs"), "{files:?}");
        assert_same_listing(&tmp.path().join("sub/deeper"));
        assert_same_listing(&tmp.path().join(".github"));
    }

    /// Every way to be, or not to be, in a working tree gives the same answer
    /// as libgit2, which shows in the hidden files.
    #[test]
    fn listing_is_unchanged_for_every_kind_of_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        write_tree(&main);
        let repository = Repository::init(&main).unwrap();
        commit(&repository, &["top.rs", ".hidden.rs", ".gitignore"]);
        repository
            .worktree("linked", &tmp.path().join("linked"), None)
            .unwrap();

        let bare = tmp.path().join("bare");
        write_tree(&bare);
        Repository::init_bare(&bare).unwrap();

        let around_bare = tmp.path().join("around_bare");
        write_tree(&around_bare);
        Repository::init_bare(around_bare.join(".bare")).unwrap();
        std::fs::write(around_bare.join(".git"), "gitdir: ./.bare\n").unwrap();

        let dangling = main.join("dangling");
        write_tree(&dangling);
        std::fs::write(dangling.join(".git"), "gitdir: ../nowhere\n").unwrap();

        let not_a_repository = main.join("not_a_repository");
        write_tree(&not_a_repository);
        std::fs::create_dir(not_a_repository.join(".git")).unwrap();

        let cases: [(PathBuf, bool); 6] = [
            (main, true),
            (tmp.path().join("linked"), true),
            (bare, false),
            (around_bare, false),
            (dangling, false),
            (not_a_repository, true),
        ];
        for (base, lists_hidden) in cases {
            let files = assert_same_listing(&base);
            assert_eq!(
                has(&files, ".hidden.rs"),
                lists_hidden,
                "{}: {files:?}",
                base.display()
            );
        }
    }

    #[test]
    fn a_picker_holds_the_listed_files_and_their_sizes() {
        let tmp = tempfile::tempdir().unwrap();
        write_tree(tmp.path());
        let files = list_files(tmp.path());

        let picker = picker_over(&CheckedRoot::folder(tmp.path()).unwrap(), &files).unwrap();

        assert_eq!(picker.base_path(), tmp.path());
        let held: Vec<ListedFile> = picker
            .get_files()
            .iter()
            .map(|file| ListedFile {
                relative: file.relative_path(&picker),
                size: file.size,
                is_binary: file.is_binary(),
            })
            .collect();
        assert_eq!(held, files);
    }
}
