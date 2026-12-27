//! `terraphim-agent librarian`: change a layer through proposals, a gate and human decisions.
//!
//! The gate, the decisions and the store are [`terraphim_librarian`]. The source text and the
//! checks that depend on it belong to a host program, which this command starts and asks over
//! stdin and stdout, one JSON value per line. The host's first line gives the units; after that
//! each layer sent gets one reply. No model is called and no agent service is started.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args as ClapArgs, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use terraphim_librarian::model::{Concept, LayerData};
use terraphim_librarian::proposal::NO_REVISION;
use terraphim_librarian::{
    Applied, Layer, Proposal, ProposalFile, Report, Row, RunDir, Sources, Store, run,
};

use crate::robot::{ResponseMeta, RobotResponse};
use crate::robot_dispatch::{classify_error, emit_robot_error_and_exit};
use crate::{CommandOutputConfig, OutputFormat, print_json_output, resolve_output_config};

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Program that holds the source text and its checks; it is run as `HOST host SOURCES`
    #[arg(long)]
    host: PathBuf,
    /// Folder of the sources, passed to the host
    #[arg(long)]
    sources: PathBuf,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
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
}

#[derive(Deserialize)]
struct Unit {
    context: String,
    text: String,
}

/// The host's first line.
#[derive(Deserialize)]
struct Hello {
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

    fn prompt_sha(&self, p: &Proposal) -> Option<String> {
        let sha = self.hello.prompts.get(p.op_name());
        Some(sha.unwrap_or(&self.hello.prompt).clone())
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

fn load(path: &Path) -> Result<ProposalFile> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    ProposalFile::parse(&text).map_err(|e| anyhow!("{e}"))
}

fn open(path: &Path) -> Result<RunDir> {
    RunDir::open(path).map_err(|e| anyhow!(e))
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

fn gate(host: &Host, store: &Path, proposals: &Path, run: &Path) -> Result<Value> {
    let file = load(proposals)?;
    let (head, layer) = Store::open(store).load_head()?;
    let head = head.as_deref().unwrap_or(NO_REVISION);
    if file.base_rev != head {
        bail!(
            "stale: the proposals were written against {}, HEAD is {head}",
            file.base_rev
        );
    }
    let report = terraphim_librarian::gate(&file, &layer, head, host);
    for p in &file.proposals {
        let r = &report.proposals[&p.id];
        let notes: Vec<&str> = r
            .reasons
            .iter()
            .chain(&r.human)
            .map(String::as_str)
            .collect();
        let word = if r.clean { "clean" } else { "REFUSED" };
        host.reply.line(format_args!(
            "{word}\t{}\t{}\t{}",
            p.id,
            p.op_name(),
            notes.join(" | ")
        ));
    }
    let clean = report.proposals.values().filter(|r| r.clean).count();
    let combined = match report.combined.as_slice() {
        [] => "none".to_string(),
        lines => lines.join(" | "),
    };
    host.reply.line(format_args!(
        "clean {clean} of {}; base alarms {}; alarms only in combination: {combined}",
        file.proposals.len(),
        report.base_alarms.len()
    ));
    open(run)?.write_gate(&report).map_err(|e| anyhow!(e))?;
    Ok(serde_json::to_value(&report)?)
}

/// The state of every proposal, reported, with the human queue written.
fn states(host: &Host, file: &ProposalFile, dir: &RunDir) -> Result<Value, String> {
    let gate = dir.gate()?;
    let rows = run::states_by(file, gate.as_ref(), &dir.verdicts()?, &dir.human()?, &|p| {
        host.prompt_sha(p)
    })?;
    for r in &rows {
        host.reply.line(format_args!(
            "{}\t{}\t{}",
            r.state.as_str(),
            r.proposal.id,
            r.proposal.op_name()
        ));
    }
    let counts = run::counts(&rows);
    let counts: Vec<String> = counts.iter().map(|(k, v)| format!("{k}={v}")).collect();
    host.reply
        .line(format_args!("states {}", counts.join("  ")));
    run::write_queue(dir, &rows)?;
    let row = |r: &Row| json!({ "id": r.proposal.id, "op": r.proposal.op_name(), "state": r.state.as_str() });
    Ok(rows.iter().map(row).collect())
}

fn apply(host: &Host, store: &Path, proposals: &Path, run: &Path) -> Result<Value> {
    let file = load(proposals)?;
    let dir = open(run)?;
    let states = states(host, &file, &dir).map_err(|e| anyhow!(e))?;
    let at = jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let prompt = |p: &Proposal| host.prompt_sha(p);
    match run::apply_by(&Store::open(store), &file, &dir, &prompt, host, &at) {
        Ok(Applied::Nothing) => {
            host.reply
                .line(format_args!("nothing approved; the layer is unchanged"));
            Ok(json!({ "states": states, "applied": [], "from": null, "to": null }))
        }
        Ok(Applied::Committed { from, to, ids }) => {
            host.reply.line(format_args!(
                "applied {}: revision {} -> {to}",
                ids.len(),
                from.as_deref().unwrap_or(NO_REVISION)
            ));
            Ok(json!({ "states": states, "applied": ids, "from": from, "to": to }))
        }
        Err(e) => bail!(e),
    }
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
        act(args, reply.clone())
    };
    let data = done.unwrap_or_else(|e| reply.fail(&e));
    if reply.output.is_machine_readable() {
        let meta = ResponseMeta::new("librarian");
        print_json_output(&RobotResponse::success(data, meta), reply.output.mode)?;
    }
    Ok(())
}

fn act(args: &Args, reply: Reply) -> Result<Value> {
    let host = Host::start(&args.host, &args.sources, reply)?;
    match &args.action {
        Action::Harvest { store, run } => harvest(&host, store, run),
        Action::Gate {
            store,
            proposals,
            run,
        } => gate(&host, store, proposals, run),
        Action::Status { proposals, run } => {
            let file = load(proposals)?;
            let states = states(&host, &file, &open(run)?).map_err(|e| anyhow!(e))?;
            Ok(json!({ "states": states }))
        }
        Action::Apply {
            store,
            proposals,
            run,
        } => apply(&host, store, proposals, run),
    }
}
