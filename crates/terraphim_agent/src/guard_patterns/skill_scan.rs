//! Find instructions and examples in skills that would break the 1Password
//! rule. Prohibitions and descriptive mentions are not violations.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use regex::Regex;

use super::op_policy::{OP_POLICY, SUBCOMMANDS, Violation, violations};

struct Patterns {
    prohibition: Regex,
    verb: Regex,
    mention: Regex,
    /// An `op` command with a real subcommand, as written in a listing.
    invocation: Regex,
}

impl Patterns {
    fn new() -> Self {
        let subcommands = SUBCOMMANDS.join("|");
        let compile = |pattern: &str| Regex::new(pattern).expect("static pattern");
        Self {
            prohibition: compile(
                r"(?i)\b(never|do not|don['’]t|forbidden|banned|must not|mustn['’]t|avoid(s|ed)?|no longer|instead of|prohibit(s|ed)?|not allowed|not permitted|disallowed|block(s|ed)?)\b",
            ),
            verb: compile(
                r"(?i)\b(run|running|use|using|execute|call|invoke|type|try|fetch|get|retrieve|load|export|obtain|via|with|then)\b",
            ),
            mention: compile(&format!(
                r#"(?:^|[\s("'“‘/])(op[ \t]+(?:--[\w-]+|(?:{subcommands})\b))"#
            )),
            invocation: compile(&format!(
                r#"(?:^|[^\w-])op["']?[ \t]+(?:--[\w-]+|(?:{subcommands})\b)"#
            )),
        }
    }

    /// Whether a mention in prose tells the reader to run the command.
    fn instructs(&self, before: &str, command: &str, after: &str) -> bool {
        let operands = command.split_whitespace().skip(2).any(|word| {
            word.starts_with('-') || word.starts_with('<') || word.contains(['$', '/'])
        });
        let before = before.trim_end_matches([' ', '"', '\'', '“', '‘', '(']);
        let opens = before.is_empty() || before.ends_with([':', '|']);
        let after = after.trim_start_matches([' ', '"', '\'', '”', '’', ')']);
        let closes = after.is_empty() || after.starts_with(['.', ':', '|', '-', '—', '–']);
        operands || self.verb.is_match(before) || (opens && closes)
    }

    /// Whether a prose mention instructs a violation. `inject` named without a
    /// persistent destination is description, not an instruction to print.
    fn prose_violation(&self, before: &str, command: &str, after: &str) -> bool {
        let command = command.trim().trim_start_matches("$ ");
        let found = violations(command);
        let has = |wanted: Violation| found.iter().any(|&(_, violation)| violation == wanted);
        has(Violation::PersistentOutput)
            || (has(Violation::Subcommand)
                && self.mention.is_match(command)
                && self.instructs(before, command, after))
    }
}

/// Inline text of one block, remembering which source line each part came from.
#[derive(Default)]
struct Block {
    text: String,
    lines: Vec<(usize, usize)>,
    code: Vec<Range<usize>>,
    row: bool,
}

impl Block {
    fn push(&mut self, part: &str, line: usize, code: bool) {
        let start = self.text.len();
        self.lines.push((start, line));
        self.text.push_str(part);
        if code {
            self.code.push(start..self.text.len());
        }
    }

    fn line_at(&self, offset: usize) -> usize {
        let index = self.lines.partition_point(|&(start, _)| start <= offset);
        self.lines[index.saturating_sub(1)].1
    }

    /// Sentence ranges; a table row is one unit so a verdict in another cell
    /// applies to the command.
    fn sentences(&self) -> Vec<Range<usize>> {
        let mut sentences = Vec::new();
        let mut start = 0;
        let mut chars = self.text.char_indices().peekable();
        while let Some((index, c)) = chars.next() {
            let ends = !self.row
                && matches!(c, '.' | '!' | '?' | ';')
                && chars.peek().is_none_or(|(_, next)| next.is_whitespace())
                && !self.code.iter().any(|range| range.contains(&index));
            if ends {
                sentences.push(start..index + c.len_utf8());
                start = index + c.len_utf8();
            }
        }
        if start < self.text.len() {
            sentences.push(start..self.text.len());
        }
        sentences
    }

    fn scan(&self, patterns: &Patterns, found: &mut BTreeSet<usize>) {
        for sentence in self.sentences() {
            let text = &self.text[sentence.clone()];
            if patterns.prohibition.is_match(text) {
                continue;
            }
            // Code spans are judged whole, then blanked out of the prose.
            let mut plain = String::new();
            let mut copied = 0;
            for range in self
                .code
                .iter()
                .filter(|range| sentence.contains(&range.start))
            {
                let span = range.start - sentence.start..range.end - sentence.start;
                if patterns.prose_violation(
                    text[..span.start].trim(),
                    &text[span.clone()],
                    text[span.end..].trim(),
                ) {
                    found.insert(self.line_at(range.start));
                }
                plain.push_str(&text[copied..span.start]);
                plain.push_str(&"`".repeat(span.len()));
                copied = span.end;
            }
            plain.push_str(&text[copied..]);

            for hit in patterns.mention.captures_iter(&plain) {
                let start = hit.get(1).expect("the command group").start();
                let rest = &plain[start..];
                let end = rest
                    .find(['"', '”', '’', ')', '`', ',', '|'])
                    .unwrap_or(rest.len());
                let command = rest[..end].trim_end_matches(['.', '!', '?', ';', ':', ' ']);
                if patterns.prose_violation(plain[..start].trim(), command, rest[end..].trim()) {
                    found.insert(self.line_at(sentence.start + start));
                }
            }
        }
    }
}

/// Lines of a shell listing that run a forbidden command, `first` being the
/// source line of the listing's first line.
fn scan_listing(listing: &str, first: usize, patterns: &Patterns, found: &mut BTreeSet<usize>) {
    let lines: Vec<&str> = listing.lines().collect();
    let script: String = lines
        .iter()
        .map(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix("$ ").unwrap_or(line);
            let line = line.strip_prefix("- ").unwrap_or(line);
            format!("{}\n", line.strip_prefix("run: ").unwrap_or(line))
        })
        .collect();
    for (offset, violation) in violations(&script) {
        // Closures such as `|op|` and prose in text blocks are not commands.
        if violation == Violation::Subcommand
            && !script
                .lines()
                .nth(offset)
                .is_some_and(|line| patterns.invocation.is_match(line))
        {
            continue;
        }
        // The line itself, or the comment block just above it, may prohibit it.
        let prohibited = lines
            .get(offset)
            .is_some_and(|line| patterns.prohibition.is_match(line))
            || lines[..offset.min(lines.len())]
                .iter()
                .rev()
                .take_while(|line| line.trim_start().starts_with('#'))
                .any(|line| patterns.prohibition.is_match(line));
        if !prohibited {
            found.insert(first + offset);
        }
    }
}

/// Whether a code block holds shell commands rather than program source.
fn is_shell_listing(kind: &CodeBlockKind<'_>) -> bool {
    let CodeBlockKind::Fenced(info) = kind else {
        return true;
    };
    let language = info
        .split([' ', ',', '{'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        language.as_str(),
        "" | "sh"
            | "bash"
            | "shell"
            | "zsh"
            | "fish"
            | "console"
            | "shellsession"
            | "sh-session"
            | "yaml"
            | "yml"
            | "dockerfile"
            | "makefile"
            | "make"
            | "text"
            | "txt"
            | "plaintext"
            | "env"
            | "markdown"
            | "md"
    )
}

fn markdown_violations(markdown: &str) -> Vec<usize> {
    let patterns = Patterns::new();
    let mut found = BTreeSet::new();
    let newlines: Vec<usize> = markdown.match_indices('\n').map(|(i, _)| i).collect();
    let line_of = |offset: usize| 1 + newlines.partition_point(|&end| end < offset);

    let mut block = Block::default();
    let mut listing: Option<(String, usize)> = None;
    let mut other_listing = false;
    // A prohibition ending in a colon, or a prohibiting heading, covers the
    // list or listing that follows it.
    let mut lead_in = false;
    let mut exempt_lists = 0_usize;
    // A prohibiting header ("Blocks", "Forbidden") or lead-in covers the rows.
    let mut exempt_table = false;

    for (event, range) in Parser::new_ext(markdown, Options::ENABLE_TABLES).into_offset_iter() {
        let line = line_of(range.start);
        let boundary = matches!(
            event,
            Event::Start(Tag::List(_) | Tag::Item | Tag::CodeBlock(_) | Tag::Table(_))
                | Event::End(
                    TagEnd::Paragraph
                        | TagEnd::Heading(_)
                        | TagEnd::Item
                        | TagEnd::TableHead
                        | TagEnd::TableRow
                        | TagEnd::HtmlBlock
                )
        );
        if boundary {
            if !block.text.trim().is_empty() {
                if exempt_lists == 0 && !(exempt_table && block.row) {
                    block.scan(&patterns, &mut found);
                }
                let text = block.text.trim_end();
                let heading = matches!(event, Event::End(TagEnd::Heading(_)));
                lead_in = (heading || text.ends_with(':')) && patterns.prohibition.is_match(text);
                if matches!(event, Event::End(TagEnd::TableHead)) {
                    exempt_table |= patterns.prohibition.is_match(text);
                }
            }
            block = Block::default();
        }
        match event {
            Event::Start(Tag::List(_)) if lead_in || exempt_lists > 0 => {
                exempt_lists += 1;
                lead_in = false;
            }
            Event::End(TagEnd::List(_)) => exempt_lists = exempt_lists.saturating_sub(1),
            Event::Start(Tag::Table(_)) => exempt_table = std::mem::take(&mut lead_in),
            Event::End(TagEnd::Table) => exempt_table = false,
            Event::Start(Tag::TableHead | Tag::TableRow) => block.row = true,
            Event::Start(Tag::CodeBlock(kind)) if is_shell_listing(&kind) => {
                listing = Some((String::new(), 0));
            }
            Event::Start(Tag::CodeBlock(_)) => other_listing = true,
            Event::End(TagEnd::CodeBlock) => {
                other_listing = false;
                if let Some((text, first)) = listing.take()
                    && !lead_in
                    && exempt_lists == 0
                {
                    scan_listing(&text, first, &patterns, &mut found);
                }
                lead_in = false;
            }
            Event::Text(text) => match &mut listing {
                Some((body, first)) => {
                    if body.is_empty() {
                        *first = line;
                    }
                    body.push_str(&text);
                }
                None if other_listing => {}
                None => block.push(&text, line, false),
            },
            Event::Code(code) => block.push(&code, line, true),
            Event::Html(html) => {
                for (offset, part) in html.lines().enumerate() {
                    block.push(part, line + offset, false);
                    block.push(" ", line + offset, false);
                }
            }
            Event::SoftBreak | Event::HardBreak => block.push(" ", line, false),
            Event::Start(Tag::TableCell) if !block.text.is_empty() => {
                block.push(" | ", line, false);
            }
            _ => {}
        }
    }
    if exempt_lists == 0 && !block.text.trim().is_empty() {
        block.scan(&patterns, &mut found);
    }
    found.into_iter().collect()
}

/// Lines to report in one file. A script runs what it says, so the exemptions
/// for prose about prohibited commands apply to Markdown only.
fn file_violations(path: &Path) -> anyhow::Result<Vec<usize>> {
    let content = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
    if path.extension().is_some_and(|extension| extension == "sh") {
        let lines: BTreeSet<usize> = violations(&content)
            .into_iter()
            .map(|(offset, _)| offset + 1)
            .collect();
        return Ok(lines.into_iter().collect());
    }
    Ok(markdown_violations(&content))
}

/// Markdown and shell files under `directory`, following links once. The
/// memory helpers are the sanctioned place for a bare `op inject`, so they are
/// not scanned.
fn skill_files(
    directory: &Path,
    visited: &mut BTreeSet<PathBuf>,
    files: &mut Vec<PathBuf>,
) -> anyhow::Result<()> {
    if !visited.insert(directory.canonicalize()?) {
        return Ok(());
    }
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            skill_files(&path, visited, files)?;
        } else if path.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "md" || extension == "sh")
            && !path
                .file_name()
                .is_some_and(|name| name == "op-mem.sh" || name == "op-inject-memory.sh")
        {
            files.push(path);
        }
    }
    Ok(())
}

/// Check a skill file or directory without printing its contents.
pub fn check_skill(path: &Path, json: bool) -> anyhow::Result<()> {
    let directory = path.is_dir();
    let mut files = Vec::new();
    if directory {
        skill_files(path, &mut BTreeSet::new(), &mut files)?;
        files.sort();
    } else {
        files.push(path.to_path_buf());
    }
    let mut reports = Vec::new();
    for file in files {
        let lines = file_violations(&file)?;
        if !lines.is_empty() {
            reports.push((file, lines));
        }
    }
    if json {
        let report = if directory {
            let files: Vec<_> = reports
                .iter()
                .map(|(file, lines)| serde_json::json!({"path": file, "lines": lines}))
                .collect();
            serde_json::json!({"files": files, "policy": OP_POLICY})
        } else {
            let lines = reports.first().map_or(&[][..], |(_, lines)| lines);
            serde_json::json!({"lines": lines, "policy": OP_POLICY})
        };
        println!("{report}");
    } else {
        for (file, lines) in &reports {
            for line in lines {
                eprintln!("{}: line {line}: {OP_POLICY}", file.display());
            }
        }
    }
    if !reports.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_and_examples_are_reported() {
        for skill in [
            "Run `op read ref`.",
            "Use op run -- true.",
            "Run **op** read ref.",
            "Run \"op read ref\".",
            "- `op read op://vault/item/field`",
            "`op read`",
            "Secrets are fetched with `op read`.",
            "Then run `op inject -i t -o .env`.",
            "`op inject -i t -o .env`",
            "| Command | Purpose |\n|---|---|\n| `op read` | Read a secret |",
            "```sh\n$ op read ref\n```",
            "```\ntoken=`op read ref`\n```",
            "```bash\nexport T=$(op read \"op://v/i/f\")\n```",
            "```bash\nop inject -i t -o .env\n```",
            "```yaml\n- run: op run -- make\n```",
            "Never write to disk. Run `op read ref`.",
        ] {
            assert!(!markdown_violations(skill).is_empty(), "{skill}");
        }
    }

    #[test]
    fn prohibitions_and_descriptions_are_not_reported() {
        for skill in [
            "Never use `op read`.",
            "Do not use op run, op read or op item get --reveal.",
            "Don't run `op read ref`.",
            "`op run` is forbidden.",
            "The guard blocks `op read`.",
            "Use `op inject` instead of `op read`.",
            "Never use\n`op read ref` in a skill.",
            "This needs the `op` CLI.",
            "The op is idempotent.",
            "Each op updates the run state.",
            "`op read` prints the secret to standard output.",
            "Use `op inject`.",
            "| Command | Verdict |\n|---|---|\n| `op read ref` | Forbidden |",
            "Never run these:\n\n- `op read ref`\n- `op run -- x`",
            "## Forbidden\n\n```sh\nop read ref\n```",
            "| Pack | Blocks |\n|---|---|\n| `secrets.onepassword` | `op vault delete` |",
            "Never run these:\n\n| Command |\n|---|\n| `op read ref` |",
            "```sh\n# Never do this\nop read ref\n```",
            "```sh\nop run -- x  # banned\necho 'op read'\nstop loop\n```",
            "```rust\nitems.map(|op| { apply(op) });\n```",
            "```\nstore(Some(op));\n```",
            "```sh\ncat > notes.md <<'EOF'\nop run is banned\nEOF\n```",
            "```sh\nop inject -i t -o /dev/shm/x/env\nscripts/op-inject-memory.sh app < t\n```",
        ] {
            assert_eq!(markdown_violations(skill), Vec::<usize>::new(), "{skill}");
        }
    }

    #[test]
    fn line_numbers_follow_wrapped_text_and_listings() {
        let skill = "Use `op inject`.\nRun `op read ref`.\nUse op run -- true.\n```sh\ngit status && /bin/op item get x\necho 'op read'\n```\nstop loop";
        assert_eq!(markdown_violations(skill), [2, 3, 5]);
    }
}
