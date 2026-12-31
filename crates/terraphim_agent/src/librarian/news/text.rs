//! Untrusted text, JSON files and paths.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;
use serde_json::ser::{Formatter, PrettyFormatter, Serializer};

/// Control and invisible characters that must not reach a page a person approves from.
pub(super) fn is_hidden(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'..='\u{9f}'
        | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// Hidden characters dropped and whitespace squashed.
pub(super) fn clean(text: &str) -> String {
    let visible: String = text.chars().filter(|c| !is_hidden(*c)).collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn has_hidden(value: &Value) -> bool {
    let bad = |s: &str| {
        s.chars()
            .any(|c| is_hidden(c) || c == '\u{2028}' || c == '\u{2029}')
    };
    match value {
        Value::String(s) => bad(s),
        Value::Object(map) => map.iter().any(|(k, v)| bad(k) || has_hidden(v)),
        Value::Array(list) => list.iter().any(has_hidden),
        _ => false,
    }
}

/// `, ` and `: ` between items, on one line.
struct Spaced;

impl Formatter for Spaced {
    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }

    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        w.write_all(b": ")
    }
}

fn serialise<T: Serialize, F: Formatter>(value: &T, formatter: F) -> Result<String> {
    let mut out = Vec::new();
    value.serialize(&mut Serializer::with_formatter(&mut out, formatter))?;
    Ok(String::from_utf8(out)?)
}

/// One line of JSON with nothing invisible in it and nothing a renderer can read as a line break.
pub(super) fn safe_json<T: Serialize>(value: &T) -> Result<String> {
    let line = serialise(value, Spaced)?;
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        if is_hidden(c) || c == '\u{2028}' || c == '\u{2029}' {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

pub(super) fn read_text(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| path.display().to_string())
}

pub(super) fn read_json(path: &Path) -> Result<Value> {
    serde_json::from_str(&read_text(path)?).with_context(|| path.display().to_string())
}

fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Replace `path` by one rename, so a reader sees the old file or the new one.
pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = parent_of(path);
    std::fs::create_dir_all(parent).with_context(|| parent.display().to_string())?;
    let mut file = tempfile::Builder::new()
        .prefix(".news-librarian-")
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644))
        .tempfile_in(parent)
        .with_context(|| parent.display().to_string())?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .map_err(|e| anyhow!("{}: {}", path.display(), e.error))?;
    Ok(())
}

/// Sorted keys, one space of indent, a final newline.
pub(super) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let sorted = serde_json::to_value(value)?;
    let text = serialise(&sorted, PrettyFormatter::with_indent(b" "))?;
    write_atomic(path, format!("{text}\n").as_bytes())
}

/// A string as the messages quote it: single quotes unless the text holds one.
pub(super) fn quoted(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() || is_hidden(c) || c == '\u{2028}' || c == '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Whether `term` stands in `text` with no letter, digit or underscore against either end.
pub(super) fn whole_word(term: &str, text: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut from = 0;
    while let Some(found) = text[from..].find(term) {
        let start = from + found;
        let end = start + term.len();
        if !text[..start].chars().next_back().is_some_and(word)
            && !text[end..].chars().next().is_some_and(word)
        {
            return true;
        }
        match text[start..].chars().next() {
            Some(c) => from = start + c.len_utf8(),
            None => break,
        }
    }
    false
}

/// `path` as seen from the folder `base`; both absolute.
pub(super) fn relative(path: &Path, base: &Path) -> String {
    let (a, b): (Vec<Component>, Vec<Component>) =
        (path.components().collect(), base.components().collect());
    let shared = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out = PathBuf::new();
    for _ in shared..b.len() {
        out.push("..");
    }
    out.extend(&a[shared..]);
    out.to_string_lossy().into_owned()
}

/// A date written exactly as YYYY-MM-DD.
pub(super) fn validate_date(value: &str) -> Result<&str> {
    let shaped = value.len() == 10
        && value.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        });
    if !shaped {
        bail!("date must match YYYY-MM-DD exactly");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hidden_characters_are_stripped_and_never_written_raw() {
        assert_eq!(clean(" A\u{202e}B\n\t c\u{1b}[31m "), "AB c[31m");
        let line = safe_json(&json!({"a": "x\u{2028}y\u{202e}", "b": [1, 2]})).unwrap();
        assert_eq!(line, r#"{"a": "x\u2028y\u202e", "b": [1, 2]}"#);
        assert!(has_hidden(&json!([{"k": "a\u{feff}"}])));
        assert!(!has_hidden(&json!({"k": "a\nb"})));
    }

    #[test]
    fn whole_words_only() {
        assert!(whole_word("flimgate", "the flimgate."));
        assert!(!whole_word("flim", "the flimgate"));
        assert!(!whole_word("gate", "flim_gate"));
        assert!(whole_word("gate", "flimgate gate"));
    }

    #[test]
    fn dates_quotes_and_relative_paths() {
        assert!(validate_date("2099-01-02").is_ok());
        for bad in ["2099-1-2", "2099-01-02}\n- x", "２０９９-01-02", ""] {
            assert!(validate_date(bad).is_err(), "{bad:?}");
        }
        assert_eq!(quoted("alpha"), "'alpha'");
        assert_eq!(quoted("a'b"), "\"a'b\"");
        assert_eq!(relative(Path::new("/r/a/b"), Path::new("/r")), "a/b");
        assert_eq!(relative(Path::new("/t/x"), Path::new("/r/s")), "../../t/x");
    }

    #[test]
    fn json_files_are_sorted_and_indented_by_one_space() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d/x.json");
        write_json(&path, &json!({"b": [], "a": {"c": 2.0}})).unwrap();
        assert_eq!(
            read_text(&path).unwrap(),
            "{\n \"a\": {\n  \"c\": 2.0\n },\n \"b\": []\n}\n"
        );
    }
}
