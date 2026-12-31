//! `terraphim-grep --rule`: reject banned calls in test code.
//!
//! The search engine finds the files that mention a banned name, with the same
//! walk, ignore rules and size limit as any search. Each of those files is then
//! read as Rust tokens, so that comments, strings, renamed imports and calls
//! split over lines need no text patterns. Anything that could hide a match
//! (an incomplete search, a skipped file, a file that does not tokenise) is an
//! error, so the check fails closed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result, bail, ensure};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use serde::Deserialize;
use terraphim_types::Thesaurus;

use crate::{GrepOptions, HybridSearcher};

/// A rule file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Name used in the report.
    pub name: String,
    /// What a finding is.
    pub message: String,
    /// What to do about a failure.
    pub advice: String,
    /// Function names that test code must not call, or import under another name.
    calls: Vec<String>,
    /// A `use` naming one of these modules may not import a banned name.
    modules: Vec<String>,
    /// Commands that a string in test code must not run with a duration.
    shell_commands: Vec<String>,
    /// Names that Blood tests must not mention.
    blood_names: Vec<String>,
    /// Backlog file, relative to the root being checked.
    allowlist: String,
    /// Matching lines the search may return before the check gives up.
    #[serde(default = "default_max_matches")]
    max_matches: usize,
}

fn default_max_matches() -> usize {
    1_000_000
}

/// One banned line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// The result of checking a tree.
#[derive(Debug)]
pub struct RuleReport {
    pub rule: Rule,
    /// Findings the allow-list does not admit.
    pub new: Vec<Finding>,
    /// Allow-list entries that no longer match: surplus count, path and line.
    pub stale: Vec<(usize, String, String)>,
    /// Findings in the tree, all of them allow-listed when `new` is empty.
    pub found: usize,
}

impl RuleReport {
    pub fn passed(&self) -> bool {
        self.new.is_empty() && self.stale.is_empty()
    }
}

/// Check the tree under `root` against the rule in `rule_file`.
///
/// # Errors
///
/// Returns an error whenever part of the tree could not be checked.
pub async fn check_rule(root: &Path, rule_file: &Path) -> Result<RuleReport> {
    let text = std::fs::read_to_string(rule_file)
        .with_context(|| format!("cannot read rule {}", rule_file.display()))?;
    let rule: Rule = serde_json::from_str(&text)
        .with_context(|| format!("invalid rule {}", rule_file.display()))?;
    ensure!(!rule.calls.is_empty(), "rule {} bans nothing", rule.name);

    let mut findings = Vec::new();
    for path in candidates(root, &rule).await? {
        let source =
            std::fs::read(root.join(&path)).with_context(|| format!("cannot read {path}"))?;
        let source = String::from_utf8_lossy(&source);
        let lines = if path.ends_with(".rs") {
            scan_rust(&rule, is_test_path(&path), &source)
                .with_context(|| format!("cannot tokenise {path}"))?
        } else {
            scan_blood(&rule, &path, &source)
        };
        let original: Vec<&str> = source.split('\n').collect();
        findings.extend(lines.into_iter().map(|line| {
            Finding {
                path: path.clone(),
                line,
                text: original
                    .get(line - 1)
                    .map_or("", |text| text.trim())
                    .to_string(),
            }
        }));
    }

    let mut allowed = read_allowlist(&root.join(&rule.allowlist))?;
    let found = findings.len();
    findings.retain(|finding| {
        match allowed.get_mut(&(finding.path.clone(), finding.text.clone())) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        }
    });
    let stale = allowed
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|((path, text), count)| (count, path, text))
        .collect();
    Ok(RuleReport {
        rule,
        new: findings,
        stale,
        found,
    })
}

/// The Rust and Blood files that mention a banned name, by search.
async fn candidates(root: &Path, rule: &Rule) -> Result<BTreeSet<String>> {
    ensure!(root.is_dir(), "{} is not a directory", root.display());
    let searcher = HybridSearcher::new(rule.name.clone(), Thesaurus::new(rule.name.clone()))
        .map_err(|error| anyhow::anyhow!("cannot build the searcher: {error}"))?
        .with_search_path(root.to_path_buf());
    let options = GrepOptions {
        max_results: rule.max_matches,
        ..GrepOptions::default()
    };
    // A Blood name such as `Clock.Live` is found by its first segment.
    let queries: BTreeSet<&str> = rule
        .calls
        .iter()
        .map(String::as_str)
        .chain(
            rule.blood_names
                .iter()
                .map(|name| name.split('.').next().unwrap_or(name)),
        )
        .collect();

    let mut files = BTreeSet::new();
    for query in queries {
        let search = searcher
            .search_phrase(query, &options)
            .await
            .map_err(|error| anyhow::anyhow!("search for {query} failed: {error}"))?;
        if search.truncation.truncated || search.truncation.matches_found_is_lower_bound {
            bail!(
                "search for {query} was truncated at {} matching lines; raise max_matches",
                rule.max_matches
            );
        }
        if let Some(skipped) = search
            .results
            .skipped_files
            .iter()
            .find(|path| is_source(path))
        {
            bail!("{skipped} is too large to search, so it cannot be checked");
        }
        files.extend(
            search
                .results
                .code_results
                .into_iter()
                .chain(search.results.doc_results)
                .map(|chunk| chunk.source)
                // `._*` files are macOS metadata, not source.
                .filter(|path| is_source(path) && !file_name(path).starts_with("._")),
        );
    }
    Ok(files)
}

fn is_source(path: &str) -> bool {
    path.ends_with(".rs") || path.ends_with(".blood")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether every line of the Rust file at `path` is test code.
fn is_test_path(path: &str) -> bool {
    let name = file_name(path);
    path.split('/').rev().skip(1).any(|part| part == "tests")
        || matches!(name, "tests.rs" | "test.rs")
        || name.ends_with("_test.rs")
        || name.ends_with("_tests.rs")
}

#[derive(Debug)]
enum Kind {
    Ident(String),
    Punct(char),
    Literal(String),
    Open(Delimiter),
    Close(Delimiter),
}

#[derive(Debug)]
struct Token {
    kind: Kind,
    line: usize,
    test: bool,
}

impl Token {
    fn new(kind: Kind, line: usize) -> Self {
        Self {
            kind,
            line,
            test: false,
        }
    }

    fn ident(&self) -> Option<&str> {
        match &self.kind {
            Kind::Ident(name) => Some(name),
            _ => None,
        }
    }

    fn is(&self, punct: char) -> bool {
        matches!(self.kind, Kind::Punct(found) if found == punct)
    }
}

/// Flatten a token tree, so that neighbours are plain indices.
fn flatten(stream: TokenStream, tokens: &mut Vec<Token>) {
    for tree in stream {
        let line = tree.span().start().line;
        let kind = match tree {
            TokenTree::Group(group) => {
                tokens.push(Token::new(Kind::Open(group.delimiter()), line));
                flatten(group.stream(), tokens);
                let close = group.span_close().start().line;
                tokens.push(Token::new(Kind::Close(group.delimiter()), close));
                continue;
            }
            TokenTree::Ident(ident) => Kind::Ident(ident.to_string()),
            TokenTree::Punct(punct) => Kind::Punct(punct.as_char()),
            TokenTree::Literal(literal) => Kind::Literal(literal.to_string()),
        };
        tokens.push(Token::new(kind, line));
    }
}

/// The index of the delimiter closing the one opened at `open`.
fn closing(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token.kind {
            Kind::Open(_) => depth += 1,
            Kind::Close(_) => {
                depth -= 1;
                if depth == 0 {
                    return index;
                }
            }
            _ => {}
        }
    }
    tokens.len() - 1
}

/// If an attribute starts at `at`, the range of what is between its brackets
/// and whether it is an inner (`#!`) attribute.
fn attribute(tokens: &[Token], at: usize) -> Option<(usize, usize, bool)> {
    if !tokens[at].is('#') {
        return None;
    }
    let inner = tokens.get(at + 1).is_some_and(|token| token.is('!'));
    let open = at + 1 + usize::from(inner);
    matches!(tokens.get(open)?.kind, Kind::Open(Delimiter::Bracket))
        .then(|| (open + 1, closing(tokens, open), inner))
}

/// `#[cfg(test)]`, `#[cfg(all(.., test))]`, `#[test]`, `#[tokio::test(..)]`.
fn is_test_attribute(body: &[Token]) -> bool {
    let mut path = body
        .iter()
        .take_while(|token| token.ident().is_some() || token.is(':'))
        .filter_map(Token::ident);
    let Some(first) = path.next() else {
        return false;
    };
    if first == "cfg" {
        // `body` is `cfg ( predicate )`.
        return match body.get(2).and_then(Token::ident) {
            Some("test") => true,
            Some("all" | "any") => body.iter().any(|token| token.ident() == Some("test")),
            _ => false,
        };
    }
    path.last().unwrap_or(first) == "test"
}

/// Mark the tokens of test items: from the attribute to the end of the item's
/// block, or to its `;`.
fn mark_test_items(tokens: &mut [Token]) {
    for at in 0..tokens.len() {
        let Some((start, end, inner)) = attribute(tokens, at) else {
            continue;
        };
        if !is_test_attribute(&tokens[start..end]) {
            continue;
        }
        let mut depth = 0isize;
        let mut last = tokens.len() - 1;
        for (index, token) in tokens.iter().enumerate().skip(end + 1) {
            match token.kind {
                Kind::Open(_) => depth += 1,
                Kind::Close(delimiter) => {
                    depth -= 1;
                    // The end of the item's block, or of whatever encloses an
                    // inner attribute or a last field.
                    if depth < 0 || (!inner && depth == 0 && delimiter == Delimiter::Brace) {
                        last = index;
                        break;
                    }
                }
                Kind::Punct(';') if depth == 0 && !inner => {
                    last = index;
                    break;
                }
                _ => {}
            }
        }
        for token in &mut tokens[at..=last] {
            token.test = true;
        }
    }
}

/// Drop `#[doc = ".."]`, which is how doc comments tokenise.
fn without_docs(tokens: Vec<Token>) -> Vec<Token> {
    let mut docs = BTreeMap::new();
    for at in 0..tokens.len() {
        if let Some((start, end, _)) = attribute(&tokens, at)
            && tokens[start].ident() == Some("doc")
        {
            docs.insert(at, end);
        }
    }
    let mut skip_to = 0;
    tokens
        .into_iter()
        .enumerate()
        .filter_map(|(index, token)| {
            if let Some(end) = docs.get(&index) {
                skip_to = end + 1;
            }
            (index >= skip_to).then_some(token)
        })
        .collect()
}

/// The lines of a Rust file that break the rule.
fn scan_rust(rule: &Rule, whole_file: bool, source: &str) -> Result<BTreeSet<usize>> {
    let stream = TokenStream::from_str(source).map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut tokens = Vec::new();
    flatten(stream, &mut tokens);
    let mut tokens = without_docs(tokens);
    mark_test_items(&mut tokens);

    let banned = |name: &str| rule.calls.iter().any(|call| call == name);
    let mut lines = BTreeSet::new();
    // Names a banned function was renamed to. Collected from the whole file: a
    // production `use` can be called from a test.
    let mut aliases = BTreeSet::new();
    for at in 0..tokens.len() {
        if tokens[at].ident() != Some("use") {
            continue;
        }
        let end = (at..tokens.len())
            .find(|&index| tokens[index].is(';'))
            .unwrap_or(tokens.len());
        let import = &tokens[at..end];
        if !import
            .iter()
            .filter_map(Token::ident)
            .any(|name| rule.modules.iter().any(|module| module == name))
        {
            continue;
        }
        for (index, token) in import.iter().enumerate() {
            if !token.ident().is_some_and(banned) {
                continue;
            }
            if whole_file || token.test {
                lines.insert(token.line);
            }
            if import.get(index + 1).and_then(Token::ident) == Some("as")
                && let Some(alias) = import.get(index + 2).and_then(Token::ident)
                && alias != "_"
            {
                aliases.insert(alias.to_string());
            }
        }
    }

    for (at, token) in tokens.iter().enumerate() {
        if !(whole_file || token.test) {
            continue;
        }
        if let Kind::Literal(literal) = &token.kind {
            lines.extend(
                shell_sleeps(rule, literal)
                    .map(|offset| token.line + literal[..offset].matches('\n').count()),
            );
        }
        let Some(name) = token.ident() else {
            continue;
        };
        let called = matches!(
            tokens.get(at + 1).map(|next| &next.kind),
            Some(Kind::Open(Delimiter::Parenthesis))
        );
        // A method (`clock.sleep(..)`) is a call on an injected clock, and
        // `fn sleep(..)` defines one.
        let before = at.checked_sub(1).map(|index| &tokens[index]);
        if !called || before.is_some_and(|prev| prev.is('.') || prev.ident() == Some("fn")) {
            continue;
        }
        // An alias is only the sleep when it is not some other module's item.
        let own_path = !before.is_some_and(|prev| prev.is(':'))
            || at
                .checked_sub(3)
                .and_then(|index| tokens[index].ident())
                .is_some_and(|root| matches!(root, "self" | "super" | "crate"));
        if banned(name) || (aliases.contains(name) && own_path) {
            lines.insert(token.line);
        }
    }
    Ok(lines)
}

/// Byte offsets in a literal where a shell sleep with a duration starts:
/// `sleep 1`, `sleep .5`, `sleep "$d"`, `sleep $(f)`, `sleep \"$d\"`.
fn shell_sleeps<'a>(rule: &'a Rule, literal: &'a str) -> impl Iterator<Item = usize> + 'a {
    rule.shell_commands.iter().flat_map(move |command| {
        literal
            .match_indices(command.as_str())
            .filter(move |&(offset, _)| {
                let before = &literal[..offset];
                // `\n` and `\t` start a line of an inline script.
                let word_start = before.ends_with("\\n")
                    || before.ends_with("\\t")
                    || !before.ends_with(|c: char| is_word(c) || c == '.' || c == '-');
                let rest = &literal[offset + command.len()..];
                let argument = rest.trim_start();
                let spaced = argument.len() < rest.len();
                let argument = argument.strip_prefix('\\').unwrap_or(argument);
                let argument = argument.strip_prefix(['"', '\'']).unwrap_or(argument);
                let argument = argument.strip_prefix('.').unwrap_or(argument);
                word_start
                    && spaced
                    && argument.starts_with(|c: char| c.is_ascii_digit() || c == '$' || c == '`')
            })
            .map(|(offset, _)| offset)
    })
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The lines of a Blood test that use a banned name or call.
fn scan_blood(rule: &Rule, path: &str, source: &str) -> BTreeSet<usize> {
    let is_test = file_name(path).starts_with("test_")
        || source
            .lines()
            .any(|line| line.trim_start().starts_with("test \""));
    if !is_test {
        return BTreeSet::new();
    }
    let banned = |code: &str| {
        let names = rule.blood_names.iter().any(|name| {
            code.match_indices(name.as_str()).any(|(offset, _)| {
                !code[..offset].ends_with(is_word)
                    && !code[offset + name.len()..].starts_with(is_word)
            })
        });
        // `sleep(..)` and `Clock.sleep(..)`, the latter being the effect that a
        // banned name belongs to.
        names
            || rule.calls.iter().any(|call| {
                code.match_indices(call.as_str()).any(|(offset, _)| {
                    let before = &code[..offset];
                    let on_effect = rule.blood_names.iter().any(|name| {
                        name.split('.').next().is_some_and(|effect| {
                            before
                                .strip_suffix('.')
                                .is_some_and(|b| b.ends_with(effect))
                        })
                    });
                    (on_effect || !before.ends_with(|c: char| is_word(c) || c == '.'))
                        && code[offset + call.len()..].trim_start().starts_with('(')
                })
            })
    };
    source
        .split('\n')
        .enumerate()
        .filter(|(_, line)| banned(line.split("//").next().unwrap_or_default()))
        .map(|(index, _)| index + 1)
        .collect()
}

/// `count<TAB>path<TAB>source line` entries; `#` starts a comment.
fn read_allowlist(file: &Path) -> Result<BTreeMap<(String, String), usize>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", file.display()));
        }
    };
    let mut allowed = BTreeMap::new();
    for (index, raw) in text.lines().enumerate() {
        if raw.trim().is_empty() || raw.starts_with('#') {
            continue;
        }
        let mut fields = raw.splitn(3, '\t');
        let (Some(Ok(count)), Some(path), Some(line)) = (
            fields.next().map(str::parse::<usize>),
            fields.next(),
            fields.next(),
        ) else {
            bail!(
                "{}:{}: expected count<TAB>path<TAB>line",
                file.display(),
                index + 1
            );
        };
        *allowed
            .entry((path.to_string(), line.to_string()))
            .or_insert(0) += count;
    }
    Ok(allowed)
}
