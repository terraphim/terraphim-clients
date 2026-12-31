//! The CLI and the server share one store and one role selection
//! (ADR-3756 revision 2, terraphim-ai#3756 comment 134090: the plain-file
//! store, with no locks, and the selection one record per field).
//!
//! A real `terraphim_server` (3.0, from terraphim-ai) and real
//! `terraphim-agent` processes run on one data directory:
//! - a role set by the CLI is read through the server's API;
//! - a role set through the server's API is read by a new CLI process;
//! - CLI and server change the role at the same time, repeatedly, and then
//!   agree on it;
//! - the server sets the role while a CLI process in a project directory sets
//!   that project's role, at the same time, repeatedly: both changes survive
//!   every round, on disk and as each process reads them (two fields, two
//!   records; the 1.x whole-file selection lost one of them);
//! - the server stays up throughout, nothing reports a locked database, and
//!   both processes use the one store at `<data>/store`.
//!
//! The server binary comes from another repository, so the test needs
//! `TERRAPHIM_SERVER3_BIN`: a `terraphim_server` built from terraphim-ai 3.0
//! (the 1.21.3 server CI installs as `TERRAPHIM_SERVER_BIN` has no shared
//! selection). It is `#[ignore]`d for that reason and is run with
//! `cargo test -p terraphim_agent --test shared_selection_two_process_test -- --ignored`.
//!
//! The survival check is shared with a planted negative that needs no server
//! and runs in every CI: two processes doing a whole-file read-modify-write of
//! the selection, ordered through their pipes so both read before either writes,
//! must lose a change, and the check must report it; the same two writers
//! writing only their own field must both survive.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terraphim_persistence::selection::SelectionFile;

#[path = "support/server_process.rs"]
mod server_process;
use server_process::ServerProcessGuard;

const API_KEY: &str = "two-process-test-key-0123456789abcdef";

struct Host {
    root: tempfile::TempDir,
}

impl Host {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let host = Self { root };
        let data = host.data();
        std::fs::create_dir_all(&data)?;
        std::fs::create_dir_all(host.path().join("haystack"))?;
        std::fs::create_dir_all(host.path().join("home"))?;
        // One settings file for both processes: one store at <data>/store,
        // and the selection at <data>/selection, shared by both.
        let settings = format!(
            "server_hostname = \"127.0.0.1:8000\"\n\
             api_endpoint = \"http://127.0.0.1:8000/api\"\n\
             initialized = \"true\"\n\
             default_data_path = \"{data}\"\n\
             role_config = \"{roles}\"\n\n\
             [profiles.file]\n\
             type = \"file\"\n\
             root = \"{data}/store\"\n",
            data = data.display(),
            roles = host.path().join("cli-roles.json").display(),
        );
        for dir in [
            host.settings_dir(),
            host.path()
                .join("home/Library/Application Support/com.aks.terraphim"),
        ] {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("settings.toml"), &settings)?;
        }
        std::fs::write(
            host.path().join("server-roles.json"),
            serde_json::to_vec(&roles_config(&host.path().join("haystack"), "Server"))?,
        )?;
        std::fs::write(
            host.path().join("cli-roles.json"),
            serde_json::to_vec(&roles_config(&host.path().join("haystack"), "Embedded"))?,
        )?;
        // A project whose roles are its own: selecting one of them in the
        // project writes only that project's choice, not the host role.
        let dot = host.project().join(".terraphim");
        std::fs::create_dir_all(&dot)?;
        let haystack = host.path().join("haystack");
        std::fs::write(
            dot.join("config.json"),
            serde_json::to_vec(&json!({
                "roles": {
                    "Alpha": role_json(&haystack, "Alpha", "alp"),
                    "Beta": role_json(&haystack, "Beta", "bet"),
                }
            }))?,
        )?;
        Ok(host)
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn data(&self) -> PathBuf {
        self.path().join("data")
    }

    fn project(&self) -> PathBuf {
        self.path().join("project")
    }

    /// The project's key in the selection: sha256 of its canonical
    /// `.terraphim` directory, as the CLI computes it.
    fn project_digest(&self) -> Result<String> {
        let dot = self.project().join(".terraphim").canonicalize()?;
        Ok(format!(
            "{:x}",
            Sha256::digest(dot.as_os_str().as_encoded_bytes())
        ))
    }

    fn selection(&self) -> SelectionFile {
        SelectionFile::new(self.data().join("selection"))
    }

    fn settings_dir(&self) -> PathBuf {
        self.path().join("xdg-config/terraphim")
    }

    /// A command with only this host's environment.
    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(self.path())
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.path().join("home"))
            .env("XDG_CONFIG_HOME", self.path().join("xdg-config"))
            .env("XDG_DATA_HOME", self.path().join("xdg-data"))
            .env("XDG_CACHE_HOME", self.path().join("xdg-cache"))
            .env("TERRAPHIM_SETTINGS_PATH", self.settings_dir())
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null());
        command
    }

    /// Runs `terraphim-agent args` to completion: (stdout, stderr).
    fn agent(&self, args: &[&str]) -> Result<(String, String)> {
        self.agent_in(self.path(), args)
    }

    /// Runs `terraphim-agent args` in `dir` to completion: (stdout, stderr).
    fn agent_in(&self, dir: &Path, args: &[&str]) -> Result<(String, String)> {
        let out = self
            .command(Path::new(env!("CARGO_BIN_EXE_terraphim-agent")))
            .current_dir(dir)
            .args(args)
            .output()
            .context("run terraphim-agent")?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        ensure!(
            out.status.success(),
            "terraphim-agent {args:?} failed ({}):\n{stderr}",
            out.status
        );
        ensure!(
            !stderr.contains("already open"),
            "terraphim-agent reported a locked database:\n{stderr}"
        );
        Ok((stdout, stderr))
    }

    fn agent_selected_role(&self) -> Result<String> {
        self.agent_selected_role_in(self.path())
    }

    fn agent_selected_role_in(&self, dir: &Path) -> Result<String> {
        let (stdout, _) = self.agent_in(dir, &["config", "show"])?;
        let start = stdout.find('{').context("config show prints JSON")?;
        let config: Value = serde_json::from_str(&stdout[start..])?;
        Ok(config["selected_role"]
            .as_str()
            .context("selected_role")?
            .to_string())
    }
}

fn role_json(haystack: &Path, name: &str, short: &str) -> Value {
    json!({
        "shortname": short,
        "name": name,
        "relevance_function": "title-scorer",
        "terraphim_it": false,
        "theme": "spacelab",
        "kg": null,
        "haystacks": [{
            "location": haystack.to_string_lossy(),
            "service": "Ripgrep",
            "read_only": true,
            "extra_parameters": {}
        }],
        "extra": {}
    })
}

/// Two roles, no knowledge graph, a local haystack: quick to load in both.
fn roles_config(haystack: &Path, id: &str) -> Value {
    let role = |name: &str, short: &str| role_json(haystack, name, short);
    json!({
        "id": id,
        "global_shortcut": "Ctrl+Shift+T",
        "roles": {
            "Engineer": role("Engineer", "eng"),
            "Reviewer": role("Reviewer", "rev"),
        },
        "default_role": "Engineer",
        "selected_role": "Engineer"
    })
}

/// Both changes of a round survive in the shared selection: the host role
/// and the project's choice. A lost update (one writer's stale copy of the
/// other field written back over it) fails here.
fn both_survive(selection: &SelectionFile, digest: &str, role: &str, project: &str) -> Result<()> {
    let seen_role = selection.role()?;
    let seen_project = selection.project(digest)?;
    ensure!(
        seen_role.as_deref() == Some(role),
        "lost update: the role is {seen_role:?}, the change was {role:?}"
    );
    ensure!(
        seen_project == Some(Some(project.to_string())),
        "lost update: the project choice is {seen_project:?}, the change was {project:?}"
    );
    Ok(())
}

/// Build a blocking client that works in certless sandboxes (e.g. `bwrap --unshare-all`
/// without `/etc/ssl/certs`), where reqwest 0.13's default platform verifier fails to
/// construct even for loopback HTTP.
fn loopback_http_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .tls_certs_only(std::iter::empty())
        .build()
        .expect("loopback HTTP client")
}

struct Server {
    process: ServerProcessGuard,
    base: String,
}

impl Server {
    fn start(host: &Host, bin: &Path) -> Result<Self> {
        let port = portpicker::pick_unused_port().context("free port")?;
        let mut command = host.command(bin);
        command
            .arg("--config")
            .arg(host.path().join("server-roles.json"))
            .env("TERRAPHIM_SERVER_HOSTNAME", format!("127.0.0.1:{port}"))
            .env("TERRAPHIM_SERVER_API_KEY", API_KEY)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        Ok(Self {
            process: ServerProcessGuard::spawn_ready(&mut command, port, Duration::from_secs(60))
                .context("start terraphim_server")?,
            base: format!("http://127.0.0.1:{port}"),
        })
    }

    fn log_text(&self) -> String {
        self.process.output_tail()
    }

    fn still_up(&mut self) -> Result<()> {
        if let Some(status) = self.process.wait_exit(Duration::ZERO) {
            bail!("terraphim_server exited ({status}):\n{}", self.log_text());
        }
        Ok(())
    }

    /// (selected_role, ETag) through `GET /config`.
    fn selected_role(&self) -> Result<(String, String)> {
        let response = loopback_http_client()
            .get(format!("{}/config", self.base))
            .bearer_auth(API_KEY)
            .send()?;
        ensure!(
            response.status().is_success(),
            "GET /config: {}",
            response.status()
        );
        let etag = response
            .headers()
            .get("etag")
            .context("ETag")?
            .to_str()?
            .to_string();
        let body: Value = response.json()?;
        Ok((
            body["config"]["selected_role"]
                .as_str()
                .context("selected_role")?
                .to_string(),
            etag,
        ))
    }

    /// Like `select_role`, but a 412 (the `If-Match` precondition failed,
    /// because another process changed the selection since `etag`) is
    /// `Ok(false)`, not an error: the server's optimistic concurrency at work.
    fn try_select_role(&self, role: &str, etag: &str) -> Result<bool> {
        let response = loopback_http_client()
            .post(format!("{}/config/selected_role", self.base))
            .bearer_auth(API_KEY)
            .header("If-Match", etag)
            .json(&json!({ "selected_role": role }))
            .send()?;
        if response.status() == reqwest::StatusCode::PRECONDITION_FAILED {
            return Ok(false);
        }
        ensure!(
            response.status().is_success(),
            "POST /config/selected_role: {} {}",
            response.status(),
            response.text().unwrap_or_default()
        );
        Ok(true)
    }

    fn select_role(&self, role: &str, etag: &str) -> Result<()> {
        let response = loopback_http_client()
            .post(format!("{}/config/selected_role", self.base))
            .bearer_auth(API_KEY)
            .header("If-Match", etag)
            .json(&json!({ "selected_role": role }))
            .send()?;
        ensure!(
            response.status().is_success(),
            "POST /config/selected_role: {} {}",
            response.status(),
            response.text().unwrap_or_default()
        );
        Ok(())
    }
}

// Ignored in this repo's CI, whose server is the installed 1.21.3. The
// release-train gate (terraphim-release-train train-gate step 9, two-process role selection)
// runs it with `--ignored` against the 3.0 terraphim_server and
// terraphim-agent built from the gated SHAs, and a failure blocks the
// release (owner decision, 2026-12-12). After 3.0 ships, clients CI moves to
// the 3.0 server and runs it on every PR (follow-up issue).
#[test]
#[ignore = "needs TERRAPHIM_SERVER3_BIN (terraphim_server 3.0); run by train-gate step 9"]
fn cli_and_server_share_the_store_and_the_role_selection() -> Result<()> {
    let bin =
        PathBuf::from(std::env::var_os("TERRAPHIM_SERVER3_BIN").context(
            "set TERRAPHIM_SERVER3_BIN to a terraphim_server built from terraphim-ai 3.0",
        )?);
    let host = Host::new()?;
    let mut server = Server::start(&host, &bin)?;
    let (role, _) = server.selected_role()?;
    assert_eq!(role, "Engineer");

    // A role set by the CLI is read through the server's API.
    host.agent(&["roles", "select", "Reviewer"])?;
    server.still_up()?;
    let (role, etag) = server.selected_role()?;
    assert_eq!(role, "Reviewer", "server log:\n{}", server.log_text());

    // A role set through the server's API is read by a new CLI process.
    server.select_role("Engineer", &etag)?;
    assert_eq!(host.agent_selected_role()?, "Engineer");

    // And once more each way, so neither direction holds by accident of the
    // starting value.
    host.agent(&["config", "set", "selected_role", "Reviewer"])?;
    let (role, etag) = server.selected_role()?;
    assert_eq!(role, "Reviewer");
    server.select_role("Engineer", &etag)?;
    assert_eq!(host.agent_selected_role()?, "Engineer");

    // Both change the role at the same time, 10 rounds: no write fails, the
    // server stays up, and afterwards both read the same role (the last
    // write of the one field wins; the store has no locks to contend for).
    for round in 0..10 {
        let (_, etag) = server.selected_role()?;
        let (cli_role, server_role) = if round % 2 == 0 {
            ("Reviewer", "Engineer")
        } else {
            ("Engineer", "Reviewer")
        };
        let api_applied = std::thread::scope(|s| -> Result<bool> {
            let cli = s.spawn(|| host.agent(&["roles", "select", cli_role]).map(|_| ()));
            let api = s.spawn(|| server.try_select_role(server_role, &etag));
            cli.join().expect("cli thread")?;
            api.join().expect("api thread")
        })?;
        server.still_up()?;
        let (seen_by_server, _) = server.selected_role()?;
        let seen_by_cli = host.agent_selected_role()?;
        assert_eq!(
            seen_by_server,
            seen_by_cli,
            "round {round}: server and CLI disagree; server log:\n{}",
            server.log_text()
        );
        if api_applied {
            assert!(seen_by_cli == cli_role || seen_by_cli == server_role);
        } else {
            // The API call was refused, so only the CLI's write happened.
            assert_eq!(seen_by_cli, cli_role, "round {round}");
        }
    }

    // Two fields at the same time, 10 rounds (the case the whole-file 1.x
    // selection lost): the server sets the role while a CLI process in the
    // project sets the project's role. Both changes survive every round, on
    // disk and as each process reads them. A refused API call fails: the
    // project write is not a change to the role.
    let project = host.project();
    let digest = host.project_digest()?;
    for round in 0..10 {
        let (_, etag) = server.selected_role()?;
        let (server_role, project_role) = if round % 2 == 0 {
            ("Reviewer", "Alpha")
        } else {
            ("Engineer", "Beta")
        };
        let api_applied = std::thread::scope(|s| -> Result<bool> {
            let cli = s.spawn(|| {
                host.agent_in(&project, &["roles", "select", project_role])
                    .map(|_| ())
            });
            let api = s.spawn(|| server.try_select_role(server_role, &etag));
            cli.join().expect("cli thread")?;
            api.join().expect("api thread")
        })?;
        server.still_up()?;
        ensure!(
            api_applied,
            "round {round}: the server refused the role change although only the project choice changed; server log:\n{}",
            server.log_text()
        );
        both_survive(&host.selection(), &digest, server_role, project_role)
            .with_context(|| format!("round {round}"))?;
        let (seen_by_server, _) = server.selected_role()?;
        assert_eq!(seen_by_server, server_role, "round {round}");
        assert_eq!(host.agent_selected_role()?, server_role, "round {round}");
        assert_eq!(
            host.agent_selected_role_in(&project)?,
            project_role,
            "round {round}"
        );
    }

    server.still_up()?;
    let log = server.log_text();
    assert!(!log.contains("already open"), "server log:\n{log}");

    // One store for both processes, and no per-instance redb files.
    assert!(host.data().join("store/FORMAT").is_file());
    let redb_files: Vec<String> = std::fs::read_dir(host.data())?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("terraphim.redb").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        redb_files.is_empty(),
        "unexpected redb files: {redb_files:?}"
    );
    // The selection is the shared field record, and it matches what both see.
    let selection = host.selection();
    assert_eq!(
        selection.role()?.as_deref(),
        Some(host.agent_selected_role()?.as_str())
    );
    Ok(())
}

// The planted negative. Two processes write different fields of one
// selection, ordered through their pipes so that both read before either
// writes. Writing back the whole selection (the 1.x selection.json
// read-modify-write) must lose the first change, and `both_survive` must say
// so; writing only one's own field (the 3.0 selection) keeps both.

const ENV_DIR: &str = "TWO_PROCESS_SELECTION_DIR";
const ENV_FIELD: &str = "TWO_PROCESS_SELECTION_FIELD";
const ENV_MODE: &str = "TWO_PROCESS_SELECTION_MODE";
const BARRIER_PREFIX: &str = "selection-barrier:";
const DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000001";

/// Tell the parent how far this writer has got. Written straight to stderr,
/// which the test harness does not capture.
fn report(step: &str) -> Result<()> {
    std::io::stderr().write_all(format!("{BARRIER_PREFIX}{step}\n").as_bytes())?;
    Ok(())
}

/// Block until the parent releases this writer.
fn await_release() -> Result<()> {
    let mut line = String::new();
    ensure!(
        std::io::stdin().read_line(&mut line)? > 0,
        "the parent closed the barrier before releasing this writer"
    );
    Ok(())
}

/// One writer: `role` sets the role to Reviewer, `project` sets the project's
/// choice to Alpha. Both read, then the role writer writes, then the project
/// writer writes.
///
/// This is the child-process entry point of
/// `a_whole_file_read_modify_write_loses_a_change`, not a test of its own:
/// without the parent's `TWO_PROCESS_SELECTION_DIR` it returns at once. The
/// parent's assertions are what this entry point is checked by.
#[test]
fn child_selection_writer() -> Result<()> {
    let Some(dir) = std::env::var_os(ENV_DIR) else {
        return Ok(());
    };
    let dir = PathBuf::from(dir);
    let field = std::env::var(ENV_FIELD)?;
    let whole_file = std::env::var(ENV_MODE)? == "whole-file";
    let selection = SelectionFile::new(dir.join("selection"));

    // Read: the whole selection as this process sees it.
    let mut role = selection.role()?;
    let mut project = selection.project(DIGEST)?;
    report("read")?;
    await_release()?;

    // Modify, then write.
    if field == "role" {
        role = Some("Reviewer".to_string());
    } else {
        project = Some(Some("Alpha".to_string()));
    }
    if whole_file || field == "role" {
        selection.set_role(role.as_deref())?;
    }
    if whole_file || field == "project" {
        match &project {
            Some(choice) => selection.set_project(DIGEST, choice.as_deref())?,
            None => selection.clear_project(DIGEST)?,
        }
    }
    report("wrote")
}

/// A spawned writer, its release pipe and its progress reports.
struct Writer {
    child: Child,
    release: ChildStdin,
    steps: mpsc::Receiver<String>,
}

impl Writer {
    fn spawn(dir: &Path, field: &str, mode: &str) -> Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--exact", "child_selection_writer"])
            .env(ENV_DIR, dir)
            .env(ENV_FIELD, field)
            .env(ENV_MODE, mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("spawn a writer")?;
        let release = child.stdin.take().context("piped stdin")?;
        let stderr = child.stderr.take().context("piped stderr")?;
        let (send, steps) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(step) = line.strip_prefix(BARRIER_PREFIX) {
                    if send.send(step.to_string()).is_err() {
                        break;
                    }
                } else {
                    eprintln!("{line}");
                }
            }
        });
        Ok(Self {
            child,
            release,
            steps,
        })
    }

    fn reached(&self, step: &str) -> Result<()> {
        let got = self
            .steps
            .recv_timeout(Duration::from_secs(60))
            .with_context(|| format!("deadlock guard: a writer never reported `{step}`"))?;
        ensure!(got == step, "a writer reported `{got}`, not `{step}`");
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        self.release.write_all(b"go\n")?;
        Ok(())
    }

    fn finish(mut self, mode: &str) -> Result<()> {
        self.reached("wrote")?;
        ensure!(self.child.wait()?.success(), "a {mode} writer failed");
        Ok(())
    }
}

/// Runs the two writers in `mode` on a fresh selection whose role is
/// Engineer and whose project has no choice; returns the selection.
fn two_writers(mode: &str) -> Result<(tempfile::TempDir, SelectionFile)> {
    let dir = tempfile::tempdir()?;
    let selection = SelectionFile::new(dir.path().join("selection"));
    selection.set_role(Some("Engineer"))?;

    let mut role = Writer::spawn(dir.path(), "role", mode)?;
    let mut project = Writer::spawn(dir.path(), "project", mode)?;
    // Both read before either writes; the role writer writes first.
    role.reached("read")?;
    project.reached("read")?;
    role.release()?;
    role.finish(mode)?;
    project.release()?;
    project.finish(mode)?;
    Ok((dir, selection))
}

#[test]
fn a_whole_file_read_modify_write_loses_a_change() -> Result<()> {
    // Per field (the 3.0 selection): both changes survive.
    let (_dir, selection) = two_writers("per-field")?;
    both_survive(&selection, DIGEST, "Reviewer", "Alpha")?;

    // Whole file (the 1.x selection): the project writer's stale copy of the
    // role is written back over the role change, and the check reports it.
    let (_dir, selection) = two_writers("whole-file")?;
    let lost = both_survive(&selection, DIGEST, "Reviewer", "Alpha")
        .expect_err("a whole-file read-modify-write must lose the role change");
    assert!(lost.to_string().contains("lost update: the role"), "{lost}");
    assert_eq!(selection.role()?.as_deref(), Some("Engineer"));
    Ok(())
}
