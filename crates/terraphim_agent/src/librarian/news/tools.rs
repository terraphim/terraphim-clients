//! `terraphim-agent` and `terraphim-grep` under a private HOME, so no live config is read or
//! changed.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json};
use terraphim_librarian::normalise;

use super::text::{read_json, read_text, write_json};

const ROLE: &str = "News Librarian";
const CANARY: &str = "news librarian canary";
const CANARY_ALIAS: &str = "librarian canary alias";
const LIMIT: Duration = Duration::from_secs(60);
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

/// Run to completion with its output captured, or kill it after [`LIMIT`].
fn run_bounded(command: Command) -> Result<Output> {
    run_within(command, LIMIT, OUTPUT_LIMIT, |_| {})
}

/// One deadline covers the process and both streams. The program gets its own process group, so
/// a failure also kills descendants that hold its pipes; every failure kills and reaps it.
///
/// The deadline starts when `started` returns. A test waits there for the program to reach the
/// state under test; [`run_bounded`] returns at once.
fn run_within(
    mut command: Command,
    limit: Duration,
    cap: usize,
    started: impl FnOnce(&Child),
) -> Result<Output> {
    let name = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .with_context(|| format!("cannot start {name}"))?;
    started(&child);
    let result = collect(&mut child, &name, limit, cap);
    if result.is_err() {
        // Fails only when no process of the group is left.
        let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
        // Both fail only when the child is already gone.
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn collect(child: &mut Child, name: &str, limit: Duration, cap: usize) -> Result<Output> {
    let deadline = Instant::now() + limit;
    let late = || anyhow!("{name} did not finish within {limit:?}");
    let (send, done) = mpsc::channel();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ];
    for (index, pipe) in pipes.into_iter().enumerate() {
        let send = send.clone();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = match pipe {
                // One byte more than allowed tells an overflow from a full stream.
                Some(pipe) => pipe
                    .take(cap as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map(|_| bytes),
                None => Ok(bytes),
            };
            // The receiver is gone only after a failure, which is already reported.
            let _ = send.send((index, read));
        });
    }
    let mut out = [Vec::new(), Vec::new()];
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now());
        let (index, read) = done.recv_timeout(left).map_err(|_| late())?;
        let bytes = read.with_context(|| format!("cannot read from {name}"))?;
        if bytes.len() > cap {
            bail!("{name} wrote more than {cap} bytes");
        }
        out[index] = bytes;
    }
    // Closed streams do not mean an ended process.
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            return Err(late());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let [stdout, stderr] = out;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn failure_tail(output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    let chars: Vec<char> = text.trim().chars().collect();
    chars[chars.len().saturating_sub(400)..].iter().collect()
}

fn markdown_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            markdown_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "md") && path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn sorted_markdown(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    markdown_files(dir, &mut out)?;
    out.sort();
    Ok(out)
}

fn program(variable: &str) -> Option<OsString> {
    std::env::var_os(variable).filter(|v| !v.is_empty())
}

/// An absolute path for a program named on the command line or found on `PATH`, because it is
/// started from other folders.
fn resolve(name: OsString) -> OsString {
    let path = PathBuf::from(&name);
    if path.components().count() > 1 {
        return std::path::absolute(&path).map_or(name, PathBuf::into_os_string);
    }
    let found = std::env::var_os("PATH").and_then(|all| {
        std::env::split_paths(&all)
            .map(|d| d.join(&path))
            .find(|p| p.is_file())
    });
    found.map_or(name, PathBuf::into_os_string)
}

pub(super) struct Tools {
    agent: OsString,
    grep_bin: OsString,
    pub root: PathBuf,
    home: tempfile::TempDir,
    merged: PathBuf,
    corpus: PathBuf,
    /// Canonical name to the reference file that holds it.
    pub sources: BTreeMap<String, String>,
    corpus_sources: BTreeMap<String, String>,
    /// Every key of the reference vocabulary, mapped to its canonical term.
    pub thesaurus: BTreeMap<String, String>,
    grep_cache: RefCell<BTreeMap<String, Vec<String>>>,
}

impl Tools {
    pub fn new(kg_dirs: &[PathBuf], root: &Path) -> Result<Self> {
        let agent = match program("TERRAPHIM_AGENT_BIN") {
            Some(bin) => resolve(bin),
            None => std::env::current_exe()?.into_os_string(),
        };
        let grep_bin = resolve(
            program("TERRAPHIM_GREP_BIN").unwrap_or_else(|| OsString::from("terraphim-grep")),
        );
        let home = tempfile::Builder::new()
            .prefix("news-librarian-")
            .tempdir()?;
        let merged = home.path().join("kg");
        let corpus = home.path().join("corpus");
        for dir in ["kg", "corpus", "haystack", "data", ".config/terraphim"] {
            std::fs::create_dir_all(home.path().join(dir))?;
        }
        let mut tools = Self {
            agent,
            grep_bin,
            root: root.to_path_buf(),
            home,
            merged,
            corpus,
            sources: BTreeMap::new(),
            corpus_sources: BTreeMap::new(),
            thesaurus: BTreeMap::new(),
            grep_cache: RefCell::default(),
        };
        let kg_dirs: Vec<&PathBuf> = kg_dirs.iter().filter(|d| d.is_dir()).collect();
        tools.build_vocabulary(&kg_dirs)?;
        tools.build_corpus(&kg_dirs)?;
        tools.thesaurus = tools.export_thesaurus()?;
        if tools.grep(CANARY_ALIAS)?.is_empty() {
            bail!("terraphim-grep did not find the canary; an empty result would mean nothing");
        }
        Ok(tools)
    }

    fn build_vocabulary(&mut self, kg_dirs: &[&PathBuf]) -> Result<()> {
        let synonyms = Regex::new(r"(?m)^synonyms::")?;
        for kg in kg_dirs {
            for path in sorted_markdown(kg)? {
                let text = String::from_utf8_lossy(&std::fs::read(&path)?).into_owned();
                if !synonyms.is_match(&text) {
                    continue;
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let target = self.merged.join(name.to_lowercase());
                if !target.exists() {
                    std::fs::write(&target, &text)?;
                    let stem = target.file_stem().unwrap_or_default().to_string_lossy();
                    self.sources
                        .insert(stem.into_owned(), path.to_string_lossy().into_owned());
                    continue;
                }
                // Same canonical name in two places: keep every alias of both.
                let held = read_text(&target)?;
                let mut aliases: Vec<&str> = Vec::new();
                for line in held.lines().chain(text.lines()) {
                    if let Some(list) = line.strip_prefix("synonyms::") {
                        for alias in list.split(',').map(str::trim) {
                            if !alias.is_empty() && !aliases.contains(&alias) {
                                aliases.push(alias);
                            }
                        }
                    }
                }
                let joined = format!("synonyms:: {}", aliases.join(", "));
                let mut kept: Vec<&str> = held
                    .lines()
                    .filter(|l| !l.starts_with("synonyms::"))
                    .collect();
                kept.push(&joined);
                std::fs::write(&target, format!("{}\n", kept.join("\n")))?;
            }
        }
        std::fs::write(
            self.merged.join(format!("{CANARY}.md")),
            format!("# {CANARY}\n\nsynonyms:: {CANARY_ALIAS}\n"),
        )?;
        Ok(())
    }

    /// Every reference note, not only those with synonyms: a mention matters too.
    fn build_corpus(&mut self, kg_dirs: &[&PathBuf]) -> Result<()> {
        for kg in kg_dirs {
            for path in sorted_markdown(kg)? {
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                let name = format!("{:05}-{file}", self.corpus_sources.len());
                std::fs::copy(&path, self.corpus.join(&name))?;
                self.corpus_sources
                    .insert(name, path.to_string_lossy().into_owned());
            }
        }
        std::fs::copy(
            self.merged.join(format!("{CANARY}.md")),
            self.corpus.join("canary.md"),
        )?;
        let mut git = Command::new("git");
        git.args(["init", "-q"]).arg(&self.corpus);
        let output = run_bounded(git)?;
        if !output.status.success() {
            bail!("git init failed: {}", failure_tail(&output));
        }
        Ok(())
    }

    fn command(&self, program: &OsString) -> Command {
        let home = self.home.path();
        let mut command = Command::new(program);
        command
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("TERRAPHIM_SETTINGS_PATH", home.join(".config/terraphim"))
            .env("TERRAPHIM_DEFAULT_DATA_PATH", home.join("data"))
            .env("TERRAPHIM_SKIP_UPDATE_CHECK", "1");
        command
    }

    fn config(&self) -> Result<PathBuf> {
        let home = self.home.path();
        let role = json!({
            "name": ROLE, "shortname": "newslib", "relevance_function": "terraphim-graph",
            "theme": "lumen", "terraphim_it": false, "llm_enabled": false,
            "haystacks": [{"location": home.join("haystack"), "service": "Ripgrep", "read_only": true}],
            "kg": {"knowledge_graph_local": {"input_type": "markdown", "path": self.merged},
                   "public": false, "publish": false},
        });
        let config = home.join("role.json");
        write_json(
            &config,
            &json!({"id": "Embedded", "default_role": ROLE, "selected_role": ROLE, "roles": {ROLE: role}}),
        )?;
        let settings = format!(
            "server_hostname = \"127.0.0.1:8000\"\napi_endpoint = \"http://localhost:8000/api\"\n\
             initialized = \"false\"\ndefault_data_path = \"{}/data\"\nrole_config = \"{}\"\n\n\
             [profiles.memory]\ntype = \"memory\"\n",
            home.display(),
            config.display()
        );
        std::fs::write(home.join(".config/terraphim/settings.toml"), settings)?;
        Ok(config)
    }

    fn run_agent(&self, args: &[&std::ffi::OsStr]) -> Result<String> {
        let mut command = self.command(&self.agent);
        command.arg("--config").arg(self.config()?).args(args);
        let output = run_bounded(command)?;
        if !output.status.success() {
            bail!(
                "terraphim-agent {} failed ({}): {}",
                args[0].to_string_lossy(),
                output.status.code().unwrap_or(-1),
                failure_tail(&output)
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn export_thesaurus(&self) -> Result<BTreeMap<String, String>> {
        let out = self.home.path().join("thesaurus.json");
        self.run_agent(&[
            "cache".as_ref(),
            "export".as_ref(),
            "--role".as_ref(),
            ROLE.as_ref(),
            "--out".as_ref(),
            out.as_os_str(),
        ])?;
        let exported = read_json(&out)?;
        let data = exported["data"]
            .as_object()
            .ok_or_else(|| anyhow!("the exported thesaurus has no data"))?;
        let keys: BTreeMap<String, String> = data
            .iter()
            .filter_map(|(k, v)| Some((normalise(k), normalise(v["nterm"].as_str()?))))
            .collect();
        if keys.get(CANARY_ALIAS).map(String::as_str) != Some(CANARY) {
            bail!("terraphim-agent did not map the canary alias; the vocabulary cannot be trusted");
        }
        Ok(keys)
    }

    /// Reference keys that terraphim-agent finds in `text`, sorted.
    pub fn matched(&self, text: &str) -> Result<Vec<String>> {
        let out = self.run_agent(&[
            "validate".as_ref(),
            "--role".as_ref(),
            ROLE.as_ref(),
            "--".as_ref(),
            text.as_ref(),
        ])?;
        let found = Regex::new(r"(?m)^\s*- (.+)$")?;
        let mut keys: Vec<String> = found
            .captures_iter(&out)
            .map(|c| normalise(&c[1]))
            .filter(|k| self.thesaurus.contains_key(k))
            .collect();
        keys.sort();
        keys.dedup();
        Ok(keys)
    }

    /// Reference files that hold `query`, by terraphim-grep, one query per call.
    ///
    /// It searches a staged copy in its own git repository: in a folder that is not one,
    /// terraphim-grep walks the enclosing repository, or returns nothing without an error.
    fn grep(&self, query: &str) -> Result<Vec<String>> {
        let mut command = self.command(&self.grep_bin);
        command
            .args(["--search-only", "--json", "--haystack", "all", "-n", "20"])
            .args(["--paths", ".", "--", query])
            .current_dir(&self.corpus);
        let output = run_bounded(command)?;
        let reply: Option<Value> = serde_json::from_slice(&output.stdout).ok();
        let chunks = reply.as_ref().and_then(|r| r["chunks"].as_array());
        // Since 3.1.3, finding nothing exits 1 with a complete, empty reply.
        let found_nothing = output.status.code() == Some(1) && chunks.is_some_and(Vec::is_empty);
        if !output.status.success() && !found_nothing {
            bail!(
                "terraphim-grep failed ({}): {}",
                output.status.code().unwrap_or(-1),
                failure_tail(&output)
            );
        }
        let mut files = Vec::new();
        for chunk in chunks.ok_or_else(|| anyhow!("terraphim-grep did not answer with chunks"))? {
            let source = chunk["source"]
                .as_str()
                .ok_or_else(|| anyhow!("a terraphim-grep chunk has no source"))?;
            let name = Path::new(source)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            files.push(
                self.corpus_sources
                    .get(name.as_ref())
                    .cloned()
                    .unwrap_or_else(|| source.to_string()),
            );
        }
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// [`Self::grep`], remembered for this run.
    pub fn files_with(&self, key: &str) -> Result<Vec<String>> {
        if let Some(files) = self.grep_cache.borrow().get(key) {
            return Ok(files.clone());
        }
        let files = self.grep(key)?;
        self.grep_cache
            .borrow_mut()
            .insert(key.to_string(), files.clone());
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{File, OpenOptions};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::mpsc::Receiver;
    use std::thread::JoinHandle;

    use super::*;

    /// How long a test waits for another process before it kills it and fails.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// Made by system call: a minimal guest has no `mkfifo` program.
    #[cfg(not(target_vendor = "apple"))]
    fn mkfifo(path: &Path) {
        use rustix::fs::{CWD, Mode, mkfifoat};

        mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR)
            .unwrap_or_else(|error| panic!("mkfifo {path:?}: {error}"));
    }

    /// `rustix` has no `mkfifoat` for Apple systems, which all ship the program.
    #[cfg(target_vendor = "apple")]
    fn mkfifo(path: &Path) {
        let made = Command::new("mkfifo").arg(path).status().unwrap();
        assert!(made.success());
    }

    fn shell(dir: &Path, script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]).current_dir(dir);
        command
    }

    /// A blocking reader of the pipe at `path` and a writer that keeps it from reporting the end
    /// before the program has opened it. Neither open can block.
    fn both_ends(path: &Path) -> (File, File) {
        let first = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .unwrap();
        let writer = OpenOptions::new().write(true).open(path).unwrap();
        let reader = File::open(path).unwrap();
        drop(first);
        (reader, writer)
    }

    /// A thread that sends the first line of `reader`, then `closed` once no writer is left.
    fn observe(reader: File) -> (JoinHandle<()>, Receiver<String>) {
        let (send, lines) = mpsc::channel();
        let watch = std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            send.send(first).unwrap();
            // Ends only when every process that holds the pipe for writing is gone.
            reader.read_to_end(&mut Vec::new()).unwrap();
            send.send("closed".to_string()).unwrap();
        });
        (watch, lines)
    }

    /// Wait for the observer to report that the pipe closed, and end `group` if it does not. The
    /// observer is joined only once it has reported, so this returns whatever holds the pipe.
    fn closed(
        watch: JoinHandle<()>,
        lines: &Receiver<String>,
        group: Pid,
        patience: Duration,
    ) -> Result<(), String> {
        let Err(missed) = lines.recv_timeout(patience) else {
            watch.join().unwrap();
            return Ok(());
        };
        // A survivor: end its group, so that the observer can end too, and then fail.
        let signalled = kill_process_group(group, Signal::KILL);
        let pipe = if lines.recv_timeout(patience).is_ok() {
            watch.join().unwrap();
            "then closed"
        } else {
            "is still open"
        };
        Err(format!(
            "a process survived ({missed}); signalling its group: {signalled:?}; the pipe {pipe}"
        ))
    }

    #[test]
    fn a_survivor_that_cannot_be_ended_is_reported_instead_of_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        mkfifo(&dir.path().join("alive"));
        mkfifo(&dir.path().join("block"));
        // This test's own writer stands for a survivor outside the group that is signalled.
        let (reader, mut survivor) = both_ends(&dir.path().join("alive"));
        let (watch, lines) = observe(reader);
        writeln!(survivor, "ready").unwrap();
        assert_eq!(lines.recv_timeout(PATIENCE).as_deref(), Ok("ready\n"));
        let mut other = shell(dir.path(), "read x <block")
            .process_group(0)
            .spawn()
            .unwrap();
        let group = Pid::from_child(&other);
        let (send, done) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            send.send(closed(watch, &lines, group, Duration::ZERO))
                .unwrap();
        });
        let report = done.recv_timeout(PATIENCE);
        // Releases the observer, so that a waiter that joined it regardless can end too.
        drop(survivor);
        waiter.join().unwrap();
        other.kill().unwrap();
        other.wait().unwrap();
        let error = report
            .expect("the wait for the observer did not end")
            .unwrap_err();
        assert!(error.contains("a process survived"), "{error}");
        assert!(error.contains("is still open"), "{error}");
    }

    /// Run `script`, which opens `alive` for writing and writes `ready` once it is in the state
    /// under test, and show that it and its descendants are killed.
    fn killed(script: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        mkfifo(&dir.path().join("alive"));
        mkfifo(&dir.path().join("block"));
        let (reader, keeper) = both_ends(&dir.path().join("alive"));
        let (watch, lines) = observe(reader);
        let mut group = None;
        let mut reached = None;
        let error = run_within(
            shell(dir.path(), script),
            // Already expired once the state under test is reached: no time has to pass.
            Duration::ZERO,
            1024,
            |child| {
                group = Some(Pid::from_child(child));
                reached = lines.recv_timeout(PATIENCE).ok();
            },
        )
        .unwrap_err()
        .to_string();
        drop(keeper);
        let ended = closed(watch, &lines, group.unwrap(), PATIENCE);
        assert_eq!(reached.as_deref(), Some("ready\n"));
        ended.unwrap();
        error
    }

    #[test]
    fn a_program_that_closes_its_streams_and_stays_is_killed() {
        let error = killed("exec 3>alive >&- 2>&-; echo ready >&3; read x <block");
        assert!(error.contains("did not finish"), "{error}");
    }

    #[test]
    fn a_descendant_that_holds_the_pipes_is_killed() {
        let error = killed("exec 3>alive; cat block & echo ready >&3; exit 0");
        assert!(error.contains("did not finish"), "{error}");
    }

    #[test]
    fn output_is_bounded_and_a_quick_program_is_unaffected() {
        let dir = tempfile::tempdir().unwrap();
        let command = shell(dir.path(), "exec cat /dev/zero");
        let error = run_within(command, PATIENCE, 1024, |_| {})
            .unwrap_err()
            .to_string();
        assert!(error.contains("more than 1024 bytes"), "{error}");

        let command = shell(dir.path(), "echo out; echo err >&2; exit 3");
        let output = run_bounded(command).unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(
            (output.stdout, output.stderr),
            (b"out\n".to_vec(), b"err\n".to_vec())
        );
    }
}
