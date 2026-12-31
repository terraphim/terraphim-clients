//! `terraphim-agent librarian`: change a layer through proposals, a gate and human decisions.
//!
//! The external-host actions start a host program, which holds the source text and its checks,
//! and ask it over stdin and stdout, one JSON value per line. The host's first line gives the
//! units; after that each layer sent gets one reply. `news` is a host built in to this binary on
//! Unix.
//! No model is called and no agent service is started.

#[path = "audit.rs"]
mod audit;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use anyhow::{Context, Result, anyhow};
use clap::{Args as ClapArgs, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use terraphim_agent::librarian::news::{self, NewsArgs};
use terraphim_agent::librarian::{self, LibrarianHost, load, open};
use terraphim_librarian::model::{Concept, LayerData};
use terraphim_librarian::proposal::NO_REVISION;
use terraphim_librarian::{Layer, Proposal, Report, Sources, Store};

use crate::robot::{ExitCode, ResponseMeta, RobotResponse};
use crate::robot_dispatch::{classify_error, emit_robot_error_and_exit};
use crate::{CommandOutputConfig, OutputFormat, print_json_output, resolve_output_config};

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Program that holds the source text and its checks; it is run as `HOST host SOURCES`
    #[arg(long)]
    host: Option<PathBuf>,
    /// Folder of the sources, passed to the host
    #[arg(long)]
    sources: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Audit a stored revision against current sources without writing to the store
    Audit {
        store: PathBuf,
        revision: String,
        /// Compare with another revision against the same sources
        #[arg(long)]
        since: Option<String>,
    },
    /// Write the host's candidates for proposals against the current layer
    Harvest { store: PathBuf, run: PathBuf },
    /// Check every proposal by machine and write gate.json
    Gate {
        store: PathBuf,
        proposals: PathBuf,
        run: PathBuf,
    },
    /// Print the state of every proposal and write the human queue
    Status { proposals: PathBuf, run: PathBuf },
    /// Apply the approved proposals as one new revision
    Apply {
        store: PathBuf,
        proposals: PathBuf,
        run: PathBuf,
    },
    /// Propose, check and apply vocabulary changes drawn from public news
    #[cfg(unix)]
    News(Box<NewsArgs>),
}

#[derive(Deserialize)]
struct Unit {
    context: String,
    text: String,
}

/// The host's first line.
#[derive(Deserialize)]
struct Hello {
    #[serde(default)]
    audit: serde_json::Value,
    units: BTreeMap<String, Unit>,
    public: BTreeSet<String>,
    /// The sha of the judge prompt for an operation that `prompts` does not name.
    prompt: String,
    prompts: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct WireLayer<'a> {
    data: &'a LayerData,
    concepts: &'a BTreeMap<String, Concept>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReport {
    alarms: Vec<String>,
    unchecked: Vec<String>,
}

/// How this run reports: text lines for a person, or one JSON envelope for a program.
#[derive(Clone)]
struct Reply {
    output: CommandOutputConfig,
    robot: bool,
    format: OutputFormat,
}

impl Reply {
    fn line(&self, text: std::fmt::Arguments<'_>) {
        if !self.output.is_machine_readable() {
            println!("{text}");
        }
    }

    fn fail(&self, error: &anyhow::Error) -> ! {
        emit_robot_error_and_exit(error, classify_error(error), self.robot, &self.format)
    }
}

struct Host {
    reply: Reply,
    child: Child,
    pipes: RefCell<(ChildStdin, BufReader<ChildStdout>)>,
    hello: Hello,
}

impl Host {
    fn start(program: &Path, sources: &Path, reply: Reply) -> Result<Self> {
        let mut child = Command::new(program)
            .arg("host")
            .arg(sources)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("host {}", program.display()))?;
        let stdin = child.stdin.take().context("host stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().context("host stdout")?);
        let mut line = String::new();
        stdout.read_line(&mut line)?;
        let hello = serde_json::from_str(&line).context("the host gave no units")?;
        Ok(Self {
            reply,
            child,
            pipes: RefCell::new((stdin, stdout)),
            hello,
        })
    }

    fn ask<T: serde::de::DeserializeOwned>(&self, what: &str, layer: &Layer) -> Result<T> {
        let mut pipes = self.pipes.borrow_mut();
        let wire = WireLayer {
            data: &layer.data,
            concepts: &layer.concepts,
        };
        let request = serde_json::to_string(&BTreeMap::from([(what, wire)]))?;
        writeln!(pipes.0, "{request}")?;
        pipes.0.flush()?;
        let mut line = String::new();
        pipes.1.read_line(&mut line)?;
        serde_json::from_str(&line).with_context(|| format!("the host gave no {what} reply"))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // The process is no longer needed; it holds no state worth a clean end.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Sources for Host {
    fn context(&self, unit: &str) -> Option<&str> {
        self.hello.units.get(unit).map(|u| u.context.as_str())
    }

    fn text(&self, unit: &str) -> Option<&str> {
        self.hello.units.get(unit).map(|u| u.text.as_str())
    }

    fn public(&self, context: &str) -> bool {
        self.hello.public.contains(context)
    }

    /// The trait has no way to report a failed check, and the gate looks only for alarms that are
    /// new, so a failure turned into an alarm could pass. The process ends here instead. Every
    /// check runs before the store is written, so nothing is half applied.
    fn check(&self, layer: &Layer) -> Report {
        match self.ask::<WireReport>("check", layer) {
            Ok(r) => Report {
                alarms: r.alarms,
                unchecked: r.unchecked,
            },
            Err(e) => self.reply.fail(&anyhow!("{e:#}; the store is unchanged")),
        }
    }
}

impl LibrarianHost for Host {
    fn prompt_sha(&self, p: &Proposal) -> Option<String> {
        let sha = self.hello.prompts.get(p.op_name());
        Some(sha.unwrap_or(&self.hello.prompt).clone())
    }
}

fn harvest(host: &Host, store: &Path, run: &Path) -> Result<Value> {
    let (head, layer) = Store::open(store).load_head()?;
    let head = head.as_deref().unwrap_or(NO_REVISION);
    let candidates: Vec<Value> = host.ask("harvest", &layer)?;
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for c in &candidates {
        *by.entry(c["kind"].as_str().unwrap_or("?")).or_default() += 1;
    }
    let counts: Vec<String> = by.iter().map(|(k, n)| format!("{k}={n}")).collect();
    host.reply.line(format_args!(
        "candidates {} against {head}",
        counts.join("  ")
    ));
    open(run)?
        .write_candidates(head, &candidates)
        .map_err(|e| anyhow!(e))?;
    Ok(json!({ "base_rev": head, "candidates": by }))
}

/// Run one action. A failure ends the process with the error contract of the other commands.
pub(crate) fn run(args: &Args, server: bool, robot: bool, format: &OutputFormat) -> Result<()> {
    let reply = Reply {
        output: resolve_output_config(robot, format.clone()),
        robot,
        format: format.clone(),
    };
    let done = if server {
        Err(anyhow!("librarian uses a local store"))
    } else {
        built_in(&args.action, &reply).unwrap_or_else(|| act(args, reply.clone()))
    };
    let data = done.unwrap_or_else(|e| reply.fail(&e));
    if reply.output.is_machine_readable() {
        let meta = ResponseMeta::new("librarian");
        print_json_output(&RobotResponse::success(data, meta), reply.output.mode)?;
    }
    Ok(())
}

/// Run an action whose host is part of this binary. `None` means an external host is needed.
#[cfg(unix)]
fn built_in(action: &Action, reply: &Reply) -> Option<Result<Value>> {
    let Action::News(news) = action else {
        return None;
    };
    let done = news::run(news, &|text| reply.line(text));
    Some(done.map_err(|e| news_failure(reply, e)))
}

/// No host is built in off Unix.
#[cfg(not(unix))]
fn built_in(_: &Action, _: &Reply) -> Option<Result<Value>> {
    None
}

/// A `news` failure keeps the message and exit status 1 that its callers already read.
#[cfg(unix)]
fn news_failure(reply: &Reply, error: anyhow::Error) -> anyhow::Error {
    if reply.output.is_machine_readable() {
        return error;
    }
    eprintln!("news-librarian: {error:#}");
    std::process::exit(ExitCode::ErrorGeneral.code().into())
}

fn act(args: &Args, reply: Reply) -> Result<Value> {
    let (Some(program), Some(sources)) = (&args.host, &args.sources) else {
        let error = anyhow!("external librarian actions need --host and --sources");
        emit_robot_error_and_exit(&error, ExitCode::ErrorUsage, reply.robot, &reply.format)
    };
    let host = Host::start(program, sources, reply.clone())?;
    let say = |text: std::fmt::Arguments<'_>| reply.line(text);
    match &args.action {
        Action::Audit {
            store,
            revision,
            since,
        } => audit::run(&host, &Store::open(store), revision, since.as_deref()),
        Action::Harvest { store, run } => harvest(&host, store, run),
        Action::Gate {
            store,
            proposals,
            run,
        } => librarian::gate(&host, &say, store, proposals, run, &|| Ok(())),
        Action::Status { proposals, run } => {
            let file = load(proposals)?;
            let states =
                librarian::states(&host, &say, &file, &open(run)?).map_err(|e| anyhow!(e))?;
            Ok(json!({ "states": states }))
        }
        Action::Apply {
            store,
            proposals,
            run,
        } => librarian::apply(&host, &say, store, proposals, run),
        #[cfg(unix)]
        Action::News(_) => unreachable!("news has its own host"),
    }
}
