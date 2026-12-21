//! Offline passage retrieval shared by the grep and agent clients.
use std::io::{BufRead, BufReader};
use std::path::{Component, Path};

use anyhow::{Context, Result, ensure};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use ignore::WalkBuilder;

use crate::RetrievedChunk;

/// Matching passages from a local folder, in path and then line order.
#[derive(Debug, serde::Serialize)]
pub struct FolderSearchResult {
    /// Matches retain their original spelling and one-based line location.
    pub chunks: Vec<RetrievedChunk>,
    /// True only after encountering another eligible match beyond the requested limit.
    pub partial: bool,
}

/// Invalid input to a folder search, distinguished from a filesystem failure.
#[derive(Debug, thiserror::Error)]
pub enum FolderSearchArgumentError {
    #[error("Enter a single line of search text, up to 512 UTF-16 code units.")]
    InvalidQuery,
    #[error("The maximum number of results must be positive.")]
    InvalidLimit,
    #[error("Choose a relative source path within the selected folder.")]
    InvalidSource,
}

/// Search the visible Markdown and plain-text files under a user-selected folder.
///
/// Matching is literal and case-insensitive. Hidden, ignored and symlinked entries
/// are skipped. Neither a server, role configuration nor a thesaurus is consulted.
///
/// # Errors
///
/// Returns a [`FolderSearchArgumentError`] for invalid input, or a filesystem
/// error if the directory or an eligible text source cannot be read.
pub fn search_folder(folder: &Path, query: &str, limit: usize) -> Result<FolderSearchResult> {
    search(folder, None, query, limit)
}

/// Search a single relative source with the same scope, ordering and visibility
/// as [`search_folder`]. Useful when reopening a passage in a large folder.
///
/// # Errors
///
/// Also fails if the selected source has moved, is ignored or is outside the scope.
pub fn search_folder_source(
    folder: &Path,
    source: &Path,
    query: &str,
    limit: usize,
) -> Result<FolderSearchResult> {
    if source.as_os_str().is_empty()
        || !source
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(FolderSearchArgumentError::InvalidSource.into());
    }
    search(folder, Some(source), query, limit)
}

fn search(
    folder: &Path,
    source: Option<&Path>,
    query: &str,
    limit: usize,
) -> Result<FolderSearchResult> {
    let query = query.trim();
    if query.is_empty() || query.encode_utf16().count() > 512 || query.chars().any(char::is_control)
    {
        return Err(FolderSearchArgumentError::InvalidQuery.into());
    }
    if limit == 0 {
        return Err(FolderSearchArgumentError::InvalidLimit.into());
    }
    let needle = query.to_lowercase();
    let root = folder
        .canonicalize()
        .with_context(|| format!("Cannot open folder {}", folder.display()))?;
    ensure!(root.is_dir(), "Expected a folder: {}", root.display());

    // A candidate can move between enumeration and reading. Open from the
    // selected directory handle to keep the read inside the user's scope.
    let directory = Dir::open_ambient_dir(&root, ambient_authority())
        .with_context(|| format!("Cannot open folder {}", root.display()))?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // The opened handle is checked below. A regular file replaced with a
        // FIFO before opening must not block waiting for a writer.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let selected = source.map(|s| root.join(s));
    let mut entries = WalkBuilder::new(&root);
    entries
        .follow_links(false)
        .parents(false)
        .git_global(false)
        .require_git(false)
        .sort_by_file_path(Path::cmp);
    if let Some(selected) = selected {
        entries.filter_entry(move |entry| selected.starts_with(entry.path()));
    }

    let mut chunks = Vec::new();
    let mut source_seen = false;
    for entry in entries.build() {
        let entry =
            entry.with_context(|| format!("Could not inspect folder {}", root.display()))?;
        let path = entry.path();
        if !entry.file_type().is_some_and(|kind| kind.is_file()) || !is_note(path) {
            continue;
        }
        let relative = path.strip_prefix(&root)?;
        if source.is_some_and(|selected| selected != relative) {
            continue;
        }
        let name = relative
            .to_str()
            .context("A note has a path that is not valid UTF-8.")?;
        if relative.components().any(|component| {
            component
                .as_os_str()
                .to_str()
                .is_some_and(|part| part.contains('\\') || part.chars().any(char::is_control))
        }) {
            continue;
        }
        source_seen = true;
        let file = directory
            .open_with(relative, &options)
            .with_context(|| format!("Could not open {name}"))?;
        ensure!(
            file.metadata()?.is_file(),
            "Source is no longer a regular file: {name}"
        );
        let mut comment_depth: usize = 0;
        for (line, text) in BufReader::new(file).lines().enumerate() {
            let text = text.with_context(|| format!("Could not read {name}"))?;
            let Some(text) = visible_note_line(text, &mut comment_depth) else {
                continue;
            };
            if text.to_lowercase().contains(&needle) {
                if chunks.len() == limit {
                    return Ok(FolderSearchResult {
                        chunks,
                        partial: true,
                    });
                }
                chunks.push(RetrievedChunk {
                    source: name.replace(std::path::MAIN_SEPARATOR, "/"),
                    content: text,
                    line_start: Some(line + 1),
                    line_end: Some(line + 1),
                    relevance_score: 1.0,
                    haystack: "docs",
                });
            }
        }
    }
    if let Some(name) = source {
        ensure!(
            source_seen,
            "Source is unavailable in the selected folder: {}",
            name.display()
        );
    }
    Ok(FolderSearchResult {
        chunks,
        partial: false,
    })
}

// Desktop stamps a task identity between the checkbox and the displayed text.
// Only that exact metadata form may share a result line with visible content.
fn visible_note_line(text: String, comment_depth: &mut usize) -> Option<String> {
    let has_delimiter = |part: &str| part.contains("<!--") || part.contains("-->");
    if *comment_depth == 0 {
        if !has_delimiter(&text) {
            return Some(text);
        }
        if let Some((prefix, marker)) = text.split_once(" <!-- terraphim:block-id:")
            && ["[ ]", "[x]", "[X]", "[\t]"]
                .iter()
                .any(|check| prefix.ends_with(check))
            && let Some((id, tail)) = marker.split_once(" -->")
            && !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            && !has_delimiter(prefix)
            && !has_delimiter(tail)
        {
            return Some(format!("{prefix}{tail}"));
        }
    }

    // Suppress every physical line touched by an ordinary comment, including
    // its interior and malformed nested comments. Never search the hidden text.
    for (index, part) in text.split("<!--").enumerate() {
        if index != 0 {
            *comment_depth += 1;
        }
        *comment_depth = comment_depth.saturating_sub(part.matches("-->").count());
    }
    None
}

fn is_note(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["md", "markdown", "mdown", "txt"]
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}
