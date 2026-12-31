//! `terraphim-agent librarian news`: propose, check and apply vocabulary changes drawn from
//! public news.
//!
//! The gate, the decisions and the store are `terraphim_librarian`; this module is the host that
//! supplies the news text as source units and runs the checks that depend on the reference
//! vocabulary. `propose` writes a clearly marked crate adapter; the manual decision path remains
//! owner-authored.
//!
//! Feed text is untrusted data. It is only ever matched, quoted and written out as JSON.

mod collect;
mod export;
mod flow;
mod lint;
mod propose;
pub(super) mod publish;
mod record;
mod render;
mod sources;
mod text;
mod tools;
mod verify;

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use clap::{Args, Subcommand};
use serde_json::Value;

use super::Say;

/// The record of the roles seen when the vocabulary was last reviewed.
const ROLES: &str = include_str!("../../../data/news_librarian/roles.json");
/// The reference vocabulary folders, relative to the repository root.
const VOCABULARY: &str = include_str!("../../../data/news_librarian/vocabulary.json");
const DEFAULT_STORE: &str = "knowledge-garden/news-librarian/store";
const DEFAULT_KG: &str = "knowledge-garden/news-librarian/kg";

#[derive(Debug, Args)]
pub struct NewsArgs {
    #[command(subcommand)]
    command: NewsCommand,
}

/// Flags that every news command takes.
#[derive(Debug, Args)]
struct Common {
    /// Folder for this run's records
    #[arg(long)]
    run: PathBuf,
    /// Librarian store [default: knowledge-garden/news-librarian/store in the repository]
    #[arg(long)]
    store: Option<PathBuf>,
    /// Extra reference vocabulary folder (repeatable)
    #[arg(long)]
    kg: Vec<PathBuf>,
    /// Repository that holds the vocabulary [default: the one around the current directory]
    #[arg(long)]
    repo: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct Proposed {
    #[command(flatten)]
    common: Common,
    /// Proposals file (JSON)
    #[arg(long)]
    proposals: PathBuf,
}

#[derive(Debug, Subcommand)]
enum NewsCommand {
    /// Snapshot the news items as source units
    Collect {
        #[command(flatten)]
        common: Common,
        /// News digest JSON
        #[arg(long)]
        digest: Option<PathBuf>,
        /// Sent digest markdown: take only these items
        #[arg(long)]
        sent: Option<PathBuf>,
        /// Self-improvement digest JSON
        #[arg(long)]
        selfimprove: Option<PathBuf>,
        /// announced-models.json from the AI weather report
        #[arg(long)]
        weather: Option<PathBuf>,
        /// YYYY-MM-DD when the digest has none
        #[arg(long)]
        date: Option<String>,
    },
    /// List known, new and alias candidates per news item
    Detect(Common),
    /// Search one term or sentence while judging an item
    Inspect {
        #[command(flatten)]
        common: Common,
        /// Term to look up (repeatable)
        #[arg(long)]
        term: Vec<String>,
        /// Sentence to match against the vocabulary (repeatable)
        #[arg(long)]
        sentence: Vec<String>,
    },
    /// Lint proposals (not the gate)
    Check(Proposed),
    /// Test retrieval of the proposed terms and synonyms, unapproved
    Preview(Proposed),
    /// Lint, then the librarian gate and status; writes review.md
    Gate(Proposed),
    /// Apply what the vocabulary owner approved
    Apply(Proposed),
    /// Build a gated, verified vocabulary PR proposal
    Propose {
        #[command(flatten)]
        proposed: Proposed,
        /// Exported vocabulary folder of the PR [default: knowledge-garden/news-librarian/kg]
        #[arg(long)]
        out: Option<PathBuf>,
        /// PR mechanism and proposer recorded in generated decisions
        #[arg(long, default_value = "pr-review:proposed-by-kaito")]
        by: String,
        /// UTC decision date for the generated adapter (YYYY-MM-DD) [default: today]
        #[arg(long)]
        date: Option<String>,
    },
    /// Write the approved vocabulary as KG files and verify retrieval
    Export {
        #[command(flatten)]
        common: Common,
        /// Exported vocabulary folder [default: knowledge-garden/news-librarian/kg]
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

/// One command's resolved folders, and where its lines go.
struct Ctx<'a> {
    say: &'a Say<'a>,
    common: &'a Common,
}

impl Ctx<'_> {
    fn run(&self) -> &Path {
        &self.common.run
    }

    /// The repository that holds the vocabulary; terraphim-grep needs a git repository.
    fn root(&self) -> Result<PathBuf> {
        let start = match &self.common.repo {
            Some(repo) => repo.clone(),
            None => std::env::current_dir()?,
        };
        let start = std::path::absolute(&start)?;
        start
            .ancestors()
            .find(|d| d.join(".git").exists())
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                anyhow!(
                    "{} is not inside a git repository; terraphim-grep needs one",
                    start.display()
                )
            })
    }

    fn store(&self) -> Result<PathBuf> {
        match &self.common.store {
            Some(store) => Ok(std::path::absolute(store)?),
            None => Ok(self.root()?.join(DEFAULT_STORE)),
        }
    }

    fn kg_out(&self, out: &Option<PathBuf>) -> Result<PathBuf> {
        match out {
            Some(out) => Ok(out.clone()),
            None => Ok(self.root()?.join(DEFAULT_KG)),
        }
    }

    /// The reply of a committed publication. Cleanup still to be done is told to a person and
    /// listed in `cleanup_pending` for a program.
    fn with_pending(&self, mut reply: Value, done: &str, pending: &[String]) -> Value {
        if !pending.is_empty() {
            (self.say)(format_args!(
                "{done}, but cleanup is pending: {}",
                pending.join("; ")
            ));
            reply["cleanup_pending"] = serde_json::json!(pending);
        }
        reply
    }

    /// `roles.json` or `vocabulary.json`: the repository's reviewed copy, else the built-in one.
    fn setting(&self, name: &str) -> Result<Value> {
        let file = self
            .root()
            .ok()
            .map(|r| r.join("automation/news-librarian").join(name))
            .filter(|f| f.is_file());
        match file {
            Some(file) => text::read_json(&file),
            None if name == "roles.json" => Ok(serde_json::from_str(ROLES)?),
            None => Ok(serde_json::from_str(VOCABULARY)?),
        }
    }

    fn vocabulary_dirs(&self, root: &Path) -> Result<Vec<PathBuf>> {
        let config = self.setting("vocabulary.json")?;
        let listed = config["vocabulary_dirs"]
            .as_array()
            .ok_or_else(|| anyhow!("vocabulary.json needs a vocabulary_dirs list"))?;
        let mut dirs: Vec<PathBuf> = listed
            .iter()
            .filter_map(Value::as_str)
            .map(|d| root.join(d))
            .collect();
        for extra in &self.common.kg {
            dirs.push(std::path::absolute(extra)?);
        }
        Ok(dirs)
    }
}

/// Run one news command. The value is the data of the machine-readable reply.
pub fn run(args: &NewsArgs, say: &Say<'_>) -> Result<Value> {
    let ctx = |common| Ctx { say, common };
    match &args.command {
        NewsCommand::Collect {
            common,
            digest,
            sent,
            selfimprove,
            weather,
            date,
        } => collect::collect(
            &ctx(common),
            &collect::Inputs {
                digest: digest.as_deref(),
                sent: sent.as_deref(),
                selfimprove: selfimprove.as_deref(),
                weather: weather.as_deref(),
                date: date.as_deref(),
            },
        ),
        NewsCommand::Detect(common) => sources::detect(&ctx(common)),
        NewsCommand::Inspect {
            common,
            term,
            sentence,
        } => sources::inspect(&ctx(common), term, sentence),
        NewsCommand::Check(p) => flow::check(&ctx(&p.common), &p.proposals),
        NewsCommand::Preview(p) => export::preview(&ctx(&p.common), &p.proposals),
        NewsCommand::Gate(p) => flow::gate(&ctx(&p.common), &p.proposals),
        NewsCommand::Apply(p) => flow::apply(&ctx(&p.common), &p.proposals),
        NewsCommand::Propose {
            proposed,
            out,
            by,
            date,
        } => propose::propose(
            &ctx(&proposed.common),
            &propose::Request {
                proposals: &proposed.proposals,
                out: out.as_deref(),
                by,
                date: date.as_deref(),
            },
        ),
        NewsCommand::Export { common, out } => export::export(&ctx(common), out),
    }
}
