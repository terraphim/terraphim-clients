//! The 1Password rule: only `op inject` may be run, and its output must stay in
//! memory or go straight into a consumer.
//!
//! This is a static check of the shell text. It is a safety net, not a security
//! boundary: `$(which op)`, variables holding the command name, symlinked
//! destinations and programs that run `op` themselves are not seen.

use super::{
    analyse_prefixes, command_basename, command_substitutions, consume_backtick_tail,
    consume_substitution_tail, is_shell_name, nested_command_strings, take_backtick_body,
};

/// Why a command breaks the rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Violation {
    /// An `op` subcommand other than `inject`.
    Subcommand,
    /// `op inject` writing somewhere that is not memory-backed.
    PersistentOutput,
    /// `op inject` printing to the terminal or transcript.
    Stdout,
}

pub(crate) const OP_POLICY: &str = "Use only op inject with private memory-backed storage: \
     run bash scripts/op-inject-memory.sh CONSUMER < TEMPLATE (or the 1password-secrets op-mem.sh)";

impl Violation {
    pub(crate) fn reason(self) -> String {
        let what = match self {
            Self::Subcommand => "Only 'op inject' is permitted",
            Self::PersistentOutput => "'op inject' output would reach persistent storage",
            Self::Stdout => "'op inject' would print secrets",
        };
        format!("{what}. {OP_POLICY}")
    }
}

/// Deepest nesting of substitutions and command strings that is followed.
const MAX_DEPTH: usize = 16;

const HELPERS: &[&str] = &["op-inject-memory.sh", "op-mem.sh"];

/// `op` subcommands, used to tell a command from the English word.
pub(super) const SUBCOMMANDS: &[&str] = &[
    "account",
    "completion",
    "connect",
    "document",
    "environment",
    "events-api",
    "group",
    "inject",
    "item",
    "plugin",
    "read",
    "run",
    "service-account",
    "signin",
    "signout",
    "update",
    "user",
    "vault",
    "whoami",
];

/// Shell words after which another command starts.
const KEYWORDS: &[&str] = &[
    "if", "then", "elif", "else", "while", "until", "do", "!", "{", "coproc", "function",
];

/// Programs that run a command given in their arguments, beyond the wrappers
/// `analyse_prefixes` already follows.
const RUNNERS: &[&str] = &[
    "chronic", "chrt", "doas", "find", "flock", "ionice", "ltrace", "parallel", "script", "ssh",
    "stdbuf", "strace", "su", "taskset", "tmux", "unbuffer", "watch", "xargs",
];

/// Consumers that copy their input to a file, the terminal or an arbitrary
/// program, so piping rendered secrets into them is not allowed.
const WRITERS: &[&str] = &[
    "awk", "base32", "base64", "bat", "bzip2", "cat", "column", "cp", "csplit", "cut", "dd",
    "egrep", "expand", "fgrep", "fold", "gpg", "grep", "gzip", "head", "hexdump", "install", "jq",
    "less", "logger", "lua", "more", "mv", "nano", "nc", "ncat", "netcat", "nl", "node", "nvim",
    "od", "openssl", "parallel", "paste", "pbcopy", "perl", "python", "python3", "rev", "rg",
    "ruby", "sed", "socat", "sort", "split", "sponge", "ssh", "strings", "tac", "tail", "tar",
    "tee", "tr", "uniq", "vi", "vim", "wl-copy", "xargs", "xclip", "xsel", "xxd", "xz", "yq",
    "zstd",
];

#[derive(Debug, Default)]
struct Word {
    text: String,
    raw: String,
    /// Bodies of the command and process substitutions in this word.
    substitutions: Vec<String>,
}

#[derive(Debug)]
struct Redirect {
    fd: Option<u32>,
    operator: &'static str,
    target: Word,
}

#[derive(Debug)]
struct Heredoc {
    body: String,
    quoted: bool,
    line: usize,
}

/// One simple command with everything that decides where its output goes.
#[derive(Debug, Default)]
struct Simple {
    line: usize,
    words: Vec<Word>,
    redirects: Vec<Redirect>,
    heredocs: Vec<Heredoc>,
    piped: bool,
}

#[derive(Default)]
struct Lexer {
    commands: Vec<Simple>,
    current: Simple,
    word: Option<Word>,
    redirect: Option<(Option<u32>, &'static str)>,
    /// Heredocs awaiting their bodies: command index, delimiter, strip tabs, quoted.
    pending: Vec<(usize, String, bool, bool)>,
    line: usize,
    /// Open parentheses, to tell a subshell from a `case` pattern.
    depth: usize,
}

impl Lexer {
    /// Append a span that runs `body` as commands.
    fn substitution(&mut self, open: &str, body: String, close: char) {
        self.line += body.matches('\n').count();
        let span = format!("{open}{body}{close}");
        let word = self.word();
        word.text.push_str(&span);
        word.raw.push_str(&span);
        word.substitutions.push(body);
    }

    /// Whether the text is inside `[[ ... ]]`, where `(`, `|` and `<` are
    /// part of the test rather than shell operators.
    fn in_test(&self) -> bool {
        let words = &self.current.words;
        words
            .iter()
            .find(|word| !KEYWORDS.contains(&word.raw.as_str()))
            .is_some_and(|word| word.raw == "[[")
            && !words.iter().chain(&self.word).any(|word| word.raw == "]]")
    }

    fn close_parenthesis(&mut self) {
        if self.depth > 0 {
            self.depth -= 1;
            self.end_command(false);
        } else {
            // The words before an unmatched `)` are a `case` pattern.
            self.word = None;
            self.redirect = None;
            self.current = Simple::default();
        }
    }

    fn word(&mut self) -> &mut Word {
        if self.current.words.is_empty() && self.current.redirects.is_empty() {
            self.current.line = self.line;
        }
        self.word.get_or_insert_with(Word::default)
    }

    fn push(&mut self, text: char) {
        let word = self.word();
        word.text.push(text);
        word.raw.push(text);
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else {
            return;
        };
        match self.redirect.take() {
            Some((_, operator @ ("<<" | "<<-"))) => {
                let quoted = word.raw.contains(['\'', '"', '\\']);
                self.pending
                    .push((self.commands.len(), word.text, operator == "<<-", quoted));
            }
            Some((fd, operator)) => self.current.redirects.push(Redirect {
                fd,
                operator,
                target: word,
            }),
            None => self.current.words.push(word),
        }
    }

    fn end_command(&mut self, piped: bool) {
        self.end_word();
        self.redirect = None;
        let heredoc_only = self.pending.iter().any(|p| p.0 == self.commands.len());
        if self.current.words.is_empty() && self.current.redirects.is_empty() && !heredoc_only {
            return;
        }
        let mut command = std::mem::take(&mut self.current);
        command.piped = piped;
        self.commands.push(command);
    }
}

fn lex(source: &str) -> Vec<Simple> {
    let mut lexer = Lexer::default();
    let mut chars = source.chars().peekable();

    while let Some(c) = chars.next() {
        if matches!(c, '(' | ')' | '|' | '&' | '<' | '>') && lexer.in_test() {
            lexer.push(c);
            continue;
        }
        match c {
            '\\' => match chars.next() {
                Some('\n') => lexer.line += 1,
                Some(next) => {
                    let word = lexer.word();
                    word.raw.push('\\');
                    word.raw.push(next);
                    word.text.push(next);
                }
                None => {}
            },
            '\'' => {
                lexer.word().raw.push('\'');
                for next in chars.by_ref() {
                    lexer.word().raw.push(next);
                    if next == '\'' {
                        break;
                    }
                    lexer.word().text.push(next);
                    lexer.line += usize::from(next == '\n');
                }
            }
            '"' => {
                lexer.word().raw.push('"');
                while let Some(next) = chars.next() {
                    match next {
                        '"' => {
                            lexer.word().raw.push('"');
                            break;
                        }
                        '\\' => {
                            let escaped = chars.next().unwrap_or('\\');
                            let word = lexer.word();
                            word.raw.push('\\');
                            word.raw.push(escaped);
                            if !matches!(escaped, '"' | '\\' | '$' | '`' | '\n') {
                                word.text.push('\\');
                            }
                            word.text.push(escaped);
                        }
                        '`' => {
                            let body = take_backtick_body(&mut chars);
                            lexer.substitution("`", body, '`');
                        }
                        '$' if chars.peek() == Some(&'(') => {
                            chars.next();
                            let body = read_substitution(&mut chars);
                            lexer.substitution("$(", body, ')');
                        }
                        other => {
                            lexer.line += usize::from(other == '\n');
                            lexer.push(other);
                        }
                    }
                }
            }
            // `$'...'` and `$"..."` are quoting, not expansion.
            '$' if matches!(chars.peek(), Some('\'' | '"')) => {}
            '$' | '<' | '>' if chars.peek() == Some(&'(') => {
                chars.next();
                let body = read_substitution(&mut chars);
                lexer.substitution(&format!("{c}("), body, ')');
            }
            '`' => {
                let body = take_backtick_body(&mut chars);
                lexer.substitution("`", body, '`');
            }
            '#' if lexer.word.is_none() => {
                while chars.peek().is_some_and(|&next| next != '\n') {
                    chars.next();
                }
            }
            ' ' | '\t' | '\r' => lexer.end_word(),
            '<' | '>' => {
                let fd = lexer
                    .word
                    .as_ref()
                    .and_then(|word| word.raw.parse::<u32>().ok());
                if fd.is_some() {
                    lexer.word = None;
                } else {
                    lexer.end_word();
                }
                let mut next_is = |wanted: char| chars.next_if_eq(&wanted).is_some();
                let operator = if c == '>' {
                    if next_is('>') {
                        ">>"
                    } else if next_is('|') {
                        ">|"
                    } else if next_is('&') {
                        ">&"
                    } else {
                        ">"
                    }
                } else if next_is('<') {
                    if next_is('<') {
                        "<<<"
                    } else if next_is('-') {
                        "<<-"
                    } else {
                        "<<"
                    }
                } else if next_is('&') {
                    "<&"
                } else if next_is('>') {
                    "<>"
                } else {
                    "<"
                };
                if lexer.current.words.is_empty() && lexer.current.redirects.is_empty() {
                    lexer.current.line = lexer.line;
                }
                lexer.redirect = Some((fd, operator));
            }
            '&' if chars.peek() == Some(&'>') => {
                chars.next();
                lexer.end_word();
                let operator = if chars.next_if_eq(&'>').is_some() {
                    "&>>"
                } else {
                    "&>"
                };
                lexer.redirect = Some((None, operator));
            }
            '&' => {
                chars.next_if_eq(&'&');
                lexer.end_command(false);
            }
            '|' => {
                let or = chars.next_if_eq(&'|').is_some();
                if !or {
                    chars.next_if_eq(&'&');
                }
                lexer.end_command(!or);
            }
            // `(( ... ))` is arithmetic: its `<<` is not a heredoc. When the inner
            // parenthesis closes on its own, `((a); b)` is a nested subshell.
            '(' if chars.peek() == Some(&'(')
                && lexer.word.is_none()
                && lexer.current.words.is_empty() =>
            {
                chars.next();
                let mut span = String::new();
                consume_substitution_tail(&mut chars, &mut span);
                let end = lexer.line + span.matches('\n').count();
                if chars.next_if_eq(&')').is_some() {
                    for body in command_substitutions(&span) {
                        lexer.substitution("$(", body, ')');
                        lexer.end_word();
                    }
                } else {
                    lexer.depth += 1;
                    let body = span.strip_suffix(')').unwrap_or(&span).to_string();
                    lexer.substitution("(", body, ')');
                    lexer.end_word();
                }
                lexer.line = end;
            }
            ';' => lexer.end_command(false),
            '(' => {
                lexer.depth += 1;
                lexer.end_command(false);
            }
            ')' => lexer.close_parenthesis(),
            '\n' => {
                lexer.end_command(false);
                lexer.line += 1;
                read_heredocs(&mut lexer, &mut chars);
            }
            other => lexer.push(other),
        }
    }
    lexer.end_command(false);
    lexer.commands
}

/// Read a `$(...)` body whose opening is consumed, up to the matching `)`.
/// Quotes, comments and heredoc bodies cannot close it: an apostrophe in a
/// heredoc would otherwise swallow the commands that follow.
fn read_substitution(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut body = String::new();
    let mut depth = 1_usize;
    let mut heredocs: Vec<(String, bool)> = Vec::new();
    let mut word_start = true;
    while let Some(c) = chars.next() {
        let at_start = std::mem::replace(&mut word_start, c.is_whitespace() || c == ';');
        match c {
            ')' if depth == 1 => return body,
            ')' => depth -= 1,
            '(' => depth += 1,
            _ => {}
        }
        body.push(c);
        match c {
            '\\' => body.extend(chars.next()),
            '\'' => {
                for next in chars.by_ref() {
                    body.push(next);
                    if next == '\'' {
                        break;
                    }
                }
            }
            '"' => {
                while let Some(next) = chars.next() {
                    body.push(next);
                    match next {
                        '"' => break,
                        '\\' => body.extend(chars.next()),
                        '$' if chars.next_if_eq(&'(').is_some() => {
                            body.push('(');
                            body.push_str(&read_substitution(chars));
                            body.push(')');
                        }
                        _ => {}
                    }
                }
            }
            '`' => consume_backtick_tail(chars, &mut body),
            '#' if at_start => {
                while let Some(next) = chars.next_if(|&next| next != '\n') {
                    body.push(next);
                }
            }
            '<' if chars.next_if_eq(&'<').is_some() => {
                body.push('<');
                if chars.next_if_eq(&'<').is_some() {
                    body.push('<');
                    continue;
                }
                let strip_tabs = chars.next_if_eq(&'-').is_some();
                if strip_tabs {
                    body.push('-');
                }
                while let Some(space) = chars.next_if(|&next| next == ' ' || next == '\t') {
                    body.push(space);
                }
                let mut delimiter = String::new();
                while let Some(next) =
                    chars.next_if(|&next| !next.is_whitespace() && !";|&<>()".contains(next))
                {
                    body.push(next);
                    if !matches!(next, '\'' | '"' | '\\') {
                        delimiter.push(next);
                    }
                }
                heredocs.push((delimiter, strip_tabs));
            }
            '\n' => {
                for (delimiter, strip_tabs) in std::mem::take(&mut heredocs) {
                    if let Some((text, rest)) = heredoc_body(chars, &delimiter, strip_tabs) {
                        body.push_str(&text);
                        body.push_str(&delimiter);
                        body.push('\n');
                        *chars = rest;
                    }
                }
            }
            _ => {}
        }
    }
    body
}

/// The lines up to the closing delimiter and what follows it, or `None` if the
/// delimiter never appears.
fn heredoc_body<'a>(
    chars: &std::iter::Peekable<std::str::Chars<'a>>,
    delimiter: &str,
    strip_tabs: bool,
) -> Option<(String, std::iter::Peekable<std::str::Chars<'a>>)> {
    let mut rest = chars.clone();
    let mut body = String::new();
    while rest.peek().is_some() {
        let line: String = rest.by_ref().take_while(|&c| c != '\n').collect();
        let candidate = if strip_tabs {
            line.trim_start_matches('\t')
        } else {
            line.as_str()
        };
        if candidate == delimiter {
            return Some((body, rest));
        }
        body.push_str(&line);
        body.push('\n');
    }
    None
}

/// Attach the bodies of the heredocs opened on the line just ended. Without a
/// closing delimiter the text is left in place and read as commands.
fn read_heredocs(lexer: &mut Lexer, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for (index, delimiter, strip_tabs, quoted) in std::mem::take(&mut lexer.pending) {
        let Some((body, rest)) = heredoc_body(chars, &delimiter, strip_tabs) else {
            continue;
        };
        let lines = body.matches('\n').count() + 1;
        if let Some(command) = lexer.commands.get_mut(index) {
            command.heredocs.push(Heredoc {
                body,
                quoted,
                line: lexer.line,
            });
        }
        lexer.line += lines;
        *chars = rest;
    }
}

/// The words from the command that actually runs, past keywords and wrappers,
/// plus command strings carried by the wrappers.
fn resolve<'a>(words: &'a [String], nested: &mut Vec<String>) -> Option<&'a [String]> {
    let mut start = 0;
    loop {
        let rest = &words[start..];
        let analysis = analyse_prefixes(rest);
        nested.extend(analysis.nested);
        let index = analysis.command?;
        // `command -v op` only looks the name up.
        let lookup = rest[..index]
            .windows(2)
            .any(|pair| pair[0] == "command" && matches!(pair[1].as_str(), "-v" | "-V"));
        if lookup {
            return None;
        }
        let head = rest[index].as_str();
        if !KEYWORDS.contains(&head) {
            return Some(&rest[index..]);
        }
        start += index + 1;
        // `function name` and `coproc name {` carry a name before the body.
        let named = head == "function"
            || (head == "coproc" && words.get(start + 1).is_some_and(|word| word == "{"));
        if named {
            start += 1;
        }
        if start >= words.len() {
            return None;
        }
    }
}

fn texts(command: &Simple) -> Vec<String> {
    command.words.iter().map(|word| word.text.clone()).collect()
}

/// Whether the command's input is run as shell text.
fn runs_its_input(command: &Simple) -> bool {
    let words = texts(command);
    words
        .iter()
        .any(|word| is_shell_name(command_basename(word)))
        || words
            .first()
            .is_some_and(|head| matches!(command_basename(head), "ssh" | "source" | "."))
}

/// Where an `op inject` writes with `-o`, or `None` for another subcommand.
fn inject_out_files(args: &[String]) -> Option<Vec<&str>> {
    let mut args = args.iter().map(String::as_str);
    loop {
        match args.next()? {
            "inject" => break,
            "--account" | "--config" | "--encoding" | "--format" | "--session" | "--vault" => {
                args.next();
            }
            "--debug" | "--no-color" | "--no-cache" | "--cache" | "--iso-timestamps" => {}
            flag if flag.starts_with("--") && flag.contains('=') => {}
            _ => return None,
        }
    }
    let mut out_files = Vec::new();
    while let Some(arg) = args.next() {
        if let Some(path) = arg.strip_prefix("--out-file=") {
            out_files.push(path);
        } else if arg == "--out-file" {
            out_files.extend(args.next());
        } else if matches!(arg, "--in-file" | "--file-mode") {
            args.next();
        } else if arg.starts_with('-') && !arg.starts_with("--") {
            // Short options may be clustered; the first of `-i`/`-o` takes
            // the rest of the word, or the next one, as its value.
            if let Some(position) = arg.find(['i', 'o']) {
                let attached = &arg[position + 1..];
                let value = if attached.is_empty() {
                    args.next()
                } else {
                    Some(attached.trim_start_matches('='))
                };
                if arg.as_bytes()[position] == b'o' {
                    out_files.extend(value);
                }
            }
        }
    }
    Some(out_files)
}

fn is_stdout_path(path: &str) -> bool {
    matches!(path, "/dev/stdout" | "/dev/fd/1" | "/proc/self/fd/1")
}

/// A lexical check: only literal memory-backed prefixes are trusted.
fn is_memory_path(path: &str, trust_runtime_dir: bool) -> bool {
    let mut roots = vec!["/dev/shm/", "/run/user/"];
    if trust_runtime_dir {
        roots.extend(["$XDG_RUNTIME_DIR/", "${XDG_RUNTIME_DIR}/"]);
    }
    let Some(rest) = roots.iter().find_map(|root| path.strip_prefix(root)) else {
        return false;
    };
    let fixed = rest.replace("${UID}", "").replace("$UID", "");
    !rest.is_empty()
        && !fixed.replace("$$", "").contains(['$', '`'])
        && !rest.split('/').any(|part| part == "..")
}

/// What a redirection does to standard output, if anything.
enum Stdout<'a> {
    File(&'a str),
    NotStdout,
}

fn stdout_target(redirect: &Redirect) -> Stdout<'_> {
    let target = redirect.target.text.as_str();
    let on_stdout = matches!(redirect.fd, None | Some(1));
    match redirect.operator {
        ">" | ">>" | ">|" if on_stdout => Stdout::File(target),
        "<>" if redirect.fd == Some(1) => Stdout::File(target),
        "&>" | "&>>" => Stdout::File(target),
        ">&" if on_stdout && target != "1" => Stdout::File(target),
        _ => Stdout::NotStdout,
    }
}

/// Whether piping secrets into this command could store or show them.
fn is_writer(command: &Simple, trust_runtime_dir: bool) -> bool {
    let words = texts(command);
    let compound = words
        .first()
        .is_some_and(|head| KEYWORDS.contains(&head.as_str()));
    let Some(run) = resolve(&words, &mut Vec::new()).filter(|_| !compound) else {
        return true;
    };
    let stores = |word: &String| {
        let name = command_basename(word);
        WRITERS.contains(&name) || is_shell_name(name)
    };
    let container = matches!(command_basename(&run[0]), "docker" | "podman" | "kubectl")
        && run.iter().any(|word| word == "exec" || word == "run");
    stores(&run[0])
        || (container && run[1..].iter().any(stores))
        || command.redirects.iter().any(|redirect| {
            matches!(stdout_target(redirect), Stdout::File(path)
                if path != "/dev/null" && path != "2" && !is_memory_path(path, trust_runtime_dir))
        })
}

struct Scan {
    trust_runtime_dir: bool,
    found: Vec<(usize, Violation)>,
}

impl Scan {
    fn text(&mut self, source: &str, line: usize, depth: usize, offset_lines: bool) {
        if depth > MAX_DEPTH {
            return;
        }
        let commands = lex(source);
        for (index, command) in commands.iter().enumerate() {
            let line = if offset_lines {
                line + command.line
            } else {
                line
            };
            self.command(command, commands.get(index + 1), line, depth);
        }
    }

    fn command(&mut self, command: &Simple, next: Option<&Simple>, line: usize, depth: usize) {
        let words = texts(command);
        let mut nested = Vec::new();
        if let Some(run) = resolve(&words, &mut nested) {
            let name = command_basename(&run[0]);
            if name == "op" {
                self.invocation(&run[1..], command, next, line);
            } else if RUNNERS.contains(&name)
                || HELPERS.contains(&name)
                || (is_shell_name(name)
                    && run
                        .iter()
                        .any(|word| HELPERS.contains(&command_basename(word))))
            {
                self.runner(name, &run[1..], command, next, line, depth);
            }
            nested.extend(nested_command_strings(run));
            if name == "trap" {
                nested.extend(run.get(1).cloned());
            }
        }
        for script in nested {
            self.text(&script, line, depth + 1, false);
        }

        for word in command
            .words
            .iter()
            .chain(command.redirects.iter().map(|redirect| &redirect.target))
        {
            for body in &word.substitutions {
                self.text(body, line, depth + 1, false);
            }
        }

        let feeds_shell =
            runs_its_input(command) || (command.piped && next.is_some_and(runs_its_input));
        for heredoc in &command.heredocs {
            if feeds_shell {
                self.text(&heredoc.body, heredoc.line, depth + 1, true);
            } else if !heredoc.quoted {
                // Quotes are literal in a heredoc, so they hide nothing.
                for body in command_substitutions(&heredoc.body.replace(['\'', '"'], " ")) {
                    self.text(&body, line, depth + 1, false);
                }
            }
        }
        if feeds_shell {
            for redirect in &command.redirects {
                if redirect.operator == "<<<" {
                    self.text(&redirect.target.text, line, depth + 1, false);
                }
            }
            if command.piped
                && words
                    .first()
                    .is_some_and(|head| matches!(command_basename(head), "echo" | "printf"))
            {
                self.text(&words[1..].join(" "), line, depth + 1, false);
            }
        }
    }

    fn runner(
        &mut self,
        name: &str,
        args: &[String],
        command: &Simple,
        next: Option<&Simple>,
        line: usize,
        depth: usize,
    ) {
        for (index, arg) in args.iter().enumerate() {
            if command_basename(arg) == "op" {
                let runs = name != "find"
                    || (index > 0
                        && matches!(
                            args[index - 1].as_str(),
                            "-exec" | "-execdir" | "-ok" | "-okdir"
                        ));
                // A lone `op` elsewhere is usually a session or file name.
                let looks_like_op = args.get(index + 1).map_or(name == "xargs", |following| {
                    following.starts_with("--") || SUBCOMMANDS.contains(&following.as_str())
                });
                if runs && looks_like_op {
                    self.invocation(&args[index + 1..], command, next, line);
                }
            } else if arg.contains(char::is_whitespace) {
                self.text(arg, line, depth + 1, false);
            }
        }
    }

    fn invocation(
        &mut self,
        args: &[String],
        command: &Simple,
        next: Option<&Simple>,
        line: usize,
    ) {
        let Some(out_files) = inject_out_files(args) else {
            self.found.push((line, Violation::Subcommand));
            return;
        };
        if let Some(violation) = self.destination(&out_files, command, next) {
            self.found.push((line, violation));
        }
    }

    fn destination(
        &self,
        out_files: &[&str],
        command: &Simple,
        next: Option<&Simple>,
    ) -> Option<Violation> {
        let in_memory = |path: &str| is_memory_path(path, self.trust_runtime_dir);
        if !out_files.is_empty() {
            if out_files
                .iter()
                .any(|path| !in_memory(path) && !is_stdout_path(path))
            {
                return Some(Violation::PersistentOutput);
            }
            if out_files.iter().all(|path| in_memory(path)) {
                return None;
            }
        }
        let targets: Vec<&str> = command
            .redirects
            .iter()
            .filter_map(|redirect| match stdout_target(redirect) {
                Stdout::File(path) => Some(path),
                Stdout::NotStdout => None,
            })
            .collect();
        // `>&2` and `>&-` leave the output on the terminal or drop it.
        if targets.iter().any(|path| matches!(*path, "2" | "-")) {
            return Some(Violation::Stdout);
        }
        if targets
            .iter()
            .any(|path| !in_memory(path) && !is_stdout_path(path))
        {
            return Some(Violation::PersistentOutput);
        }
        if !targets.is_empty() && targets.iter().all(|path| in_memory(path)) {
            return None;
        }
        match next {
            Some(consumer) if command.piped => {
                is_writer(consumer, self.trust_runtime_dir).then_some(Violation::PersistentOutput)
            }
            _ => Some(Violation::Stdout),
        }
    }
}

/// Every violation in `source`, with the zero-based line it starts on.
pub(crate) fn violations(source: &str) -> Vec<(usize, Violation)> {
    let mut scan = Scan {
        trust_runtime_dir: !source.contains("XDG_RUNTIME_DIR="),
        found: Vec::new(),
    };
    scan.text(source, 0, 0, true);
    scan.found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(command: &str) -> Option<Violation> {
        violations(command).first().map(|found| found.1)
    }

    #[test]
    fn other_subcommands_are_blocked_in_every_shell_form() {
        for command in [
            "op read ref",
            "op",
            "op whoami",
            "op --account inject read ref",
            "/usr/local/bin/op read ref",
            "\\op read ref",
            "\"op\" read ref",
            "time -p op read ref",
            "exec -a x op read ref",
            "2>/dev/null op read ref",
            ">/tmp/x op read ref",
            "</dev/null op read ref",
            "case x in x) op read ref;; esac",
            "f() { op read ref; }; f",
            "function f { op read ref; }",
            "coproc op read ref",
            "coproc NAME { op read ref; }",
            "if op read ref; then true; fi",
            "{ op run -- true; }",
            "(op run -- true)",
            "echo ref | xargs op read",
            "echo read ref | xargs op",
            "xargs -I{} op read {}",
            "stdbuf -oL op read ref",
            "doas op read ref",
            "find . -exec op read ref \\;",
            "tmux new -d op read ref",
            "tmux new -d 'op read ref'",
            "tmux send-keys -t s 'op read ref' Enter",
            "ssh host op read ref",
            "ssh host 'op item get x'",
            "sudo -u root op item get x --reveal",
            "env A=1 op --account=demo item get x",
            "bash -c 'op read ref'",
            "sh -c 'op read ref'",
            "eval op read ref",
            "echo $(op read ref)",
            "echo \"`op read ref`\"",
            "diff <(op read a) b",
            "export T=$(op read ref)",
            "bash <<'EOF'\nop read ref\nEOF",
            "cat <<'EOF' | sh\nop read ref\nEOF",
            "ssh host <<EOF\nop read ref\nEOF",
            "cat <<EOF\n$(op read ref)\nEOF",
            "bash <<< 'op read ref'",
            "echo 'op read ref' | bash",
            "(( x = 1 << 2 ))\nop read ref\n2",
            "(( $(op read ref) ))",
            "(( x = `op read ref` + 1 ))",
            "(( x = $(echo $(op read ref)) ))",
            "((op read ref); true)",
            "((true); op read ref)",
            "((true); (op read ref))",
            "((true); true); op read ref",
            "bash scripts/op-inject-memory.sh op read ref",
            "git commit -m \"$(cat <<'EOF'\nDon't\nEOF\n)\" && op read ref",
            "echo \"$(true # don't\n)\"; op read ref",
            "[[ -n $x ]]&& op read ref",
            "trap 'op read ref' EXIT",
            "case $x in a|b) op read ref ;; esac",
        ] {
            assert_eq!(first(command), Some(Violation::Subcommand), "{command}");
        }
    }

    #[test]
    fn inject_must_not_reach_persistent_storage() {
        for command in [
            "op inject -i t -o /home/x/.env",
            "op inject -i t -o.env",
            "op inject -i t -fo .env",
            "op inject --out-file=.env -i t",
            "op inject --out-file .env",
            "op inject -i t > /home/x/.env",
            "op inject -i t >> ~/.env",
            "op inject -i t &> log",
            "op inject -i t > /tmp/x",
            "op inject -i t > /dev/shm/../home/x",
            "op inject -i t > /dev/shm/$name",
            "op inject -i t > \"$dir/out\"",
            "XDG_RUNTIME_DIR=/home/x; op inject -i t > $XDG_RUNTIME_DIR/f",
            "op inject -i t > /dev/shm/a > b",
            "op inject -i t | tee /home/x/secret",
            "op inject -i t | sudo tee f",
            "op inject -i t | cat",
            "op inject -i t | dd of=f",
            "op inject -i t | consumer > out",
            "op inject -i t | docker exec -i c tee f",
            "op inject -i t | { cat; }",
            "op inject -i t | (cat > f)",
            "git status && op inject -i t -o out",
        ] {
            assert_eq!(
                first(command),
                Some(Violation::PersistentOutput),
                "{command}"
            );
        }
    }

    #[test]
    fn inject_must_not_print() {
        for command in [
            "op inject",
            "op inject -i t",
            "echo '{{ op://v/i/f }}' | op inject",
            "set -x; op inject -i t",
            "op inject -i t && echo done",
            "op inject -i t || true",
            "op inject -i t >&2",
            "op inject -i t 1>&2 | consumer",
            "op inject -i t -o /dev/stdout",
            "x=$(op inject -i t)",
            "cat <(op inject -i t)",
        ] {
            assert_eq!(first(command), Some(Violation::Stdout), "{command}");
        }
    }

    #[test]
    fn memory_destinations_consumers_and_mentions_are_allowed() {
        for command in [
            "op inject -i t -o /dev/shm/x/env",
            "op inject -i t > /run/user/1000/env",
            "op inject -i t >/run/user/$UID/env",
            "op inject -i t -o \"$XDG_RUNTIME_DIR/env\"",
            "op inject -i t > ${XDG_RUNTIME_DIR}/env 2>/dev/null",
            "op --account demo inject -i t | docker compose -f - up",
            "op inject -i t 2>&1 | kubectl apply -f -",
            "op inject -i t |\n  wrangler secret bulk",
            "op inject -i t -o /dev/stdout | consumer",
            "scripts/op-inject-memory.sh consumer < template",
            "bash op-mem.sh env template -- make deploy",
            "command -v op",
            "which op",
            "stop loop",
            "git log --grep='op read'",
            "echo 'op run'",
            "tmux kill-session -t op",
            "find . -name op -type f",
            "(( op = 1 << 2 ))\necho $op",
            "((op inject -i t | consumer); true)",
            "case $x in\n  op) echo ;;\n  a|op) echo ;;\nesac",
            "[[ $x =~ (op|y) ]] && echo",
            "if [[ $x =~ ^(op|y)$ ]]; then echo; fi",
            "# op read ref",
            "git commit -F - <<'EOF'\nop read is forbidden\nEOF",
            "cat > notes.md <<'EOF'\nop run is banned; don't use it\nEOF",
            "git commit -m \"$(cat <<'EOF'\nop read is forbidden\nEOF\n)\"",
        ] {
            assert_eq!(first(command), None, "{command}");
        }
    }
}
