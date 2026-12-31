use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use terraphim_automata::AutomataPath;
#[cfg(feature = "llm")]
use terraphim_grep::openrouter_client;
use terraphim_grep::{
    GrepOptions, GrepResult, Haystack, HybridSearcher, MatchedBy, SearchTruncation,
    SufficiencyJudge, TerraphimGrep,
};
use terraphim_types::{NormalizedTerm, NormalizedTermValue, Thesaurus};
use terraphim_update::{TerraphimUpdater, UpdaterConfig};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

#[derive(Parser, Debug)]
#[command(name = "terraphim-grep")]
#[command(
    version,
    about = "Intelligent hybrid grep with RLM fallback and KG curation",
    after_help = "\
The words update, check-update and help are commands only when given alone; with other arguments they are queries.
To search for one on its own, use `terraphim-grep -- update`.
To update, prefer --self-update or --check-update, which take no query and no search flag."
)]
struct Args {
    #[arg(help = "Search query")]
    query: Option<String>,

    #[arg(long, exclusive = true, help = "Update to the latest version")]
    self_update: bool,

    #[arg(long, exclusive = true, help = "Check for updates without installing")]
    check_update: bool,

    #[arg(
        short = 'C',
        long,
        default_value = "0",
        help = "Context lines before/after match"
    )]
    context: usize,

    #[arg(
        short = 'n',
        long,
        default_value = "50",
        help = "Maximum number of results"
    )]
    max_results: usize,

    #[arg(
        short = 'H',
        long,
        value_enum,
        default_value = "all",
        help = "Haystack to search"
    )]
    haystack: HaystackArg,

    #[arg(long, help = "Force RLM fallback for all queries")]
    force_rlm: bool,

    #[arg(long, help = "Include LLM-generated answer")]
    answer: bool,

    #[arg(
        long,
        help = "Match the query only as one phrase",
        long_help = "Match the query only as one phrase. Without this flag, a query of three or \
                     more words that matches nothing as a phrase is read as a question, and the \
                     passages that rank best for its words are returned"
    )]
    exact: bool,

    /// Hard-disable LLM synthesis for this run (see terraphim/terraphim-clients#81).
    ///
    /// Synthesis is already opt-in, but this also skips building the LLM client, so a
    /// stray `OPENROUTER_API_KEY` in the environment cannot cost a single network call.
    #[arg(
        long,
        visible_alias = "no-rlm",
        conflicts_with_all = ["answer", "force_rlm"],
        help = "Never use the LLM: return retrieved chunks only"
    )]
    search_only: bool,

    /// Search a local folder for literal, case-insensitive Markdown and plain-text passages.
    #[arg(long, value_name = "PATH", conflicts_with_all = [
        "paths", "files", "role", "thesaurus", "role_config", "kg_path",
        "context", "haystack", "force_rlm", "answer",
    ])]
    folder: Option<PathBuf>,

    /// Search just this relative source within --folder (for reopening a passage).
    #[arg(long, requires = "folder", value_name = "RELATIVE_FILE")]
    source: Option<PathBuf>,

    #[arg(long, help = "Output JSON format")]
    json: bool,

    #[arg(
        long,
        num_args = 1..,
        help = "Search paths (default: current directory)"
    )]
    paths: Vec<PathBuf>,

    #[arg(
        long,
        help = "Search file names instead of file contents (fuzzy filename mode)"
    )]
    files: bool,

    #[arg(
        long,
        help = "Role to use for search (name, display name, or shortname from ~/.config/terraphim/embedded_config.json)"
    )]
    role: Option<String>,

    #[arg(long, help = "Thesaurus path")]
    thesaurus: Option<PathBuf>,

    #[arg(
        long,
        help = "Path to a JSON file containing a terraphim_config::Role with LLM/router settings"
    )]
    role_config: Option<PathBuf>,

    #[arg(long, help = "KG directory for persisting learned concepts")]
    kg_path: Option<PathBuf>,

    /// Check a rule over the tree given by --paths (default: current directory).
    #[arg(long, value_name = "FILE", conflicts_with_all = [
        "query", "folder", "role", "thesaurus", "role_config", "kg_path", "context",
        "max_results", "haystack", "force_rlm", "answer", "files", "search_only",
        "exact", "json",
    ])]
    rule: Option<PathBuf>,
}

/// Self-update commands. Backed by the shared `terraphim_update` crate
/// (same R2 manifest backend + GitHub fallback as `terraphim-agent`).
#[derive(Debug)]
enum Command {
    CheckUpdate,
    Update,
}

/// What an argument list asks for.
#[derive(Debug)]
enum Action {
    Search(Box<Args>),
    Update(Command),
}

/// Decide between searching and updating (terraphim-clients#677).
///
/// `update`, `check-update` and `help` are commands only when one of them is the
/// sole argument, because scripts use those bare forms. Beside any other
/// argument each is an ordinary query. `argv` starts with the program name.
fn decide(argv: impl IntoIterator<Item = OsString>) -> Result<Action, clap::Error> {
    let mut argv: Vec<OsString> = argv.into_iter().collect();
    if let [_, word] = argv.as_mut_slice() {
        let flag = match word.to_str() {
            Some("update") => Some("--self-update"),
            Some("check-update") => Some("--check-update"),
            Some("help") => Some("--help"),
            _ => None,
        };
        if let Some(flag) = flag {
            *word = flag.into();
        }
    }

    let args = Args::try_parse_from(argv)?;
    Ok(if args.self_update {
        Action::Update(Command::Update)
    } else if args.check_update {
        Action::Update(Command::CheckUpdate)
    } else {
        Action::Search(Box::new(args))
    })
}

#[derive(Debug, Clone, ValueEnum)]
enum HaystackArg {
    All,
    Code,
    Docs,
}

#[allow(clippy::derivable_impls)]
impl Default for HaystackArg {
    fn default() -> Self {
        HaystackArg::All
    }
}

impl From<HaystackArg> for Haystack {
    fn from(arg: HaystackArg) -> Self {
        match arg {
            HaystackArg::All => Haystack::All,
            HaystackArg::Code => Haystack::Code,
            HaystackArg::Docs => Haystack::Docs,
        }
    }
}

impl From<Haystack> for HaystackArg {
    fn from(arg: Haystack) -> Self {
        match arg {
            Haystack::All => HaystackArg::All,
            Haystack::Code => HaystackArg::Code,
            Haystack::Docs => HaystackArg::Docs,
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,terraphim_grep=debug"));

    tracing_subscriber::registry()
        .with(fmt::layer().with_writer(std::io::stderr))
        .with(filter)
        .init();
}

/// Build the updater for `terraphim-grep`. Defaults to the R2 manifest backend
/// (`downloads.terraphim.ai`) with the GitHub Releases fallback — same as the
/// agent, via the shared `terraphim_update` crate.
fn grep_updater() -> TerraphimUpdater {
    let config = UpdaterConfig::new("terraphim-grep").with_version(env!("CARGO_PKG_VERSION"));
    TerraphimUpdater::new(config)
}

/// The result of running `update` (`check_and_update`), decoupled from the
/// actual `println!`/`std::process::exit` side effects so the decision is
/// testable with an injected `TerraphimUpdater` and doesn't require spawning
/// a subprocess. Mirrors `terraphim_agent`'s `UpdateCommandOutcome`.
#[derive(Debug)]
enum UpdateCommandOutcome {
    /// Update completed (or determined not needed): caller should print the
    /// status and exit 0. Current, unchanged behavior. Holds the legacy
    /// `UpdateStatus` variants only (Gitea #247 packaged-install
    /// regression) -- `classify_update_status` never puts a
    /// `PackageManaged` value here.
    Applied(terraphim_update::UpdateStatus),
    /// A refusal: package-managed (Gitea #247, when linked against a
    /// pacman-aware `terraphim_update`) or -- fail-closed -- any other
    /// `UpdateStatus` this crate doesn't recognize by name. Caller should
    /// print `message` and exit 1 -- the existing generic failure code,
    /// reused deliberately pending Gitea #181's stable exit-code taxonomy.
    PackageManagedRefusal { message: String },
    /// The update failed for a reason unrelated to package management.
    /// Caller should print `message` and exit 1. Current, unchanged
    /// behavior.
    Failed { message: String },
}

/// Classify a completed `check_and_update()` status.
///
/// Semver-compatible by construction (Gitea #247 packaged-install
/// regression: `cargo install terraphim_grep` resolves the currently
/// *published* `terraphim_update`, which predates the `PackageManaged`
/// variant and the `policy` module entirely). Only the legacy `UpdateStatus`
/// variants (`Updated`, `UpToDate`, `Available`, `Failed`) are matched by
/// name; everything else falls through a fail-closed `other` arm that
/// renders guidance via `Display` instead of naming the variant. With the
/// workspace-local, pacman-aware `terraphim_update` that arm is exactly
/// `PackageManaged` (whose `Display` impl embeds the stable
/// `sudo pacman -Syu` guidance); with the published `terraphim_update` the
/// arm is simply unreachable.
fn classify_update_status(status: terraphim_update::UpdateStatus) -> UpdateCommandOutcome {
    match status {
        terraphim_update::UpdateStatus::Updated { .. }
        | terraphim_update::UpdateStatus::UpToDate(_)
        | terraphim_update::UpdateStatus::Available { .. } => UpdateCommandOutcome::Applied(status),
        terraphim_update::UpdateStatus::Failed(message) => UpdateCommandOutcome::Failed { message },
        other => UpdateCommandOutcome::PackageManagedRefusal {
            message: format!("terraphim-grep update was refused: {other}"),
        },
    }
}

/// Run `check_and_update()` on `updater` and classify the result via
/// [`classify_update_status`].
async fn classify_update_result(updater: &TerraphimUpdater) -> UpdateCommandOutcome {
    match updater.check_and_update().await {
        Ok(status) => classify_update_status(status),
        Err(e) => UpdateCommandOutcome::Failed {
            message: e.to_string(),
        },
    }
}

async fn handle_update_command(command: Command) -> Result<()> {
    let updater = grep_updater();
    match command {
        Command::CheckUpdate => {
            println!("Checking for terraphim-grep updates...");
            // The exit-code contract says a failed check is a failure: a
            // caller that only looks at the exit code must not read "the
            // check failed" as "there is no update" (terraphim-clients#515).
            // A check installs nothing, so a copy that a package manager owns
            // is reported, not refused (terraphim-clients#709).
            match updater.check_update().await? {
                terraphim_update::UpdateStatus::Failed(message) => {
                    eprintln!("Update failed: {message}");
                    std::process::exit(1);
                }
                status => {
                    println!("{status}");
                    Ok(())
                }
            }
        }
        Command::Update => {
            println!("Updating terraphim-grep...");
            match classify_update_result(&updater).await {
                UpdateCommandOutcome::Applied(status) => {
                    println!("{status}");
                    Ok(())
                }
                UpdateCommandOutcome::PackageManagedRefusal { message } => {
                    eprintln!("{message}");
                    std::process::exit(1);
                }
                UpdateCommandOutcome::Failed { message } => {
                    eprintln!("Update failed: {message}");
                    std::process::exit(1);
                }
            }
        }
    }
}

/// Discover project-level config from `.terraphim/` directory.
///
/// Returns the `.terraphim/` path if found, enabling auto-discovery of
/// thesaurus, role config, and KG path without CLI flags.
fn discover_project_dir() -> Option<std::path::PathBuf> {
    terraphim_config::project::discover(None).ok().flatten()
}

fn load_project_config() -> Option<(PathBuf, terraphim_config::project::ProjectConfig)> {
    let dir = discover_project_dir()?;
    let config = terraphim_config::project::ProjectConfig::load_from_dir(&dir).ok()?;
    Some((dir, config))
}

fn resolve_role_name(
    explicit_role: Option<&str>,
    project_config: Option<&terraphim_config::project::ProjectConfig>,
) -> Result<String> {
    if let Some(config) = project_config
        && let Some(role) = config.resolve_role_name(explicit_role)?
    {
        return Ok(role);
    }

    Ok(explicit_role.unwrap_or("default").to_string())
}

fn push_unique_candidate(candidates: &mut Vec<String>, candidate: impl Into<String>) {
    let candidate = candidate.into();
    if !candidate.is_empty() && !candidates.contains(&candidate) {
        candidates.push(candidate);
    }
}

fn thesaurus_role_candidates(
    role_name: &str,
    project_config: Option<&terraphim_config::project::ProjectConfig>,
) -> Vec<String> {
    let mut candidates = Vec::new();
    push_unique_candidate(&mut candidates, role_name);

    if let Some(config) = project_config {
        if let Some(role) = config.roles.get(role_name)
            && let Some(shortname) = &role.shortname
        {
            push_unique_candidate(&mut candidates, shortname);
        }

        for (key, role) in &config.roles {
            if role.name.to_string() == role_name {
                push_unique_candidate(&mut candidates, key);
                if let Some(shortname) = &role.shortname {
                    push_unique_candidate(&mut candidates, shortname);
                }
            }
        }
    }

    candidates
}

fn discover_project_thesaurus(dir: &Path, role_name: &str) -> Option<PathBuf> {
    let project_config = terraphim_config::project::ProjectConfig::load_from_dir(dir).ok();
    for candidate in thesaurus_role_candidates(role_name, project_config.as_ref()) {
        if let Some(path) = terraphim_config::project::discover_thesaurus(dir, &candidate) {
            tracing::info!("Using project thesaurus: {:?}", path);
            return Some(path);
        }
    }

    None
}

/// The tokens of a role or file name, lowercased and split on separators.
///
/// `AI Engineer`, `ai-engineer` and `ai_engineer` all become
/// `["ai", "engineer"]`.
fn name_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether a thesaurus file belongs to the requested role.
///
/// The project convention is `thesaurus-<role>.json`; the filesystem
/// heuristic looks for `*_thesaurus.json`. A file is only accepted when the
/// role's tokens appear in it as a contiguous run, so a thesaurus for another
/// role cannot silently replace the requested role's vocabulary
/// (terraphim-clients#515).
fn thesaurus_file_matches_role(file_name: &str, role_name: &str) -> bool {
    let stem = file_name.strip_suffix(".json").unwrap_or(file_name);
    let role_tokens = name_tokens(role_name);
    if role_tokens.is_empty() {
        return false;
    }
    let file_tokens = name_tokens(stem);
    file_tokens
        .windows(role_tokens.len())
        .any(|window| window == role_tokens.as_slice())
}

/// Whether the resolved role is a real role or the fallback.
///
/// `determine_role_name` returns "default" when neither `--role` nor the
/// project configuration names a role. In that case no file can be
/// role-scoped, and the filesystem heuristic may take any `*_thesaurus.json` -
/// the guess it has always made - but says so in the log.
fn role_is_unknown(role_name: &str, role_requested: bool) -> bool {
    !role_requested && role_name.eq_ignore_ascii_case("default")
}

/// Find thesaurus path with project config priority.
///
/// Resolution order:
///   1. `.terraphim/thesaurus-<role>.json` or the matching role shortname (project config)
///   2. `*_thesaurus.json` in CWD or nearby directories (filesystem heuristic)
///
/// The filesystem heuristic is **role-aware**: when the role is known, only a
/// file whose name mentions that role is accepted, because a thesaurus for
/// another role silently replaces the requested role's vocabulary
/// (terraphim-clients#515).
fn find_default_thesaurus(role_name: &str, role_requested: bool) -> Option<PathBuf> {
    if let Some(dir) = discover_project_dir()
        && let Some(path) = discover_project_thesaurus(&dir, role_name)
    {
        return Some(path);
    }

    let role_unknown = role_is_unknown(role_name, role_requested);
    let possible_paths = vec![
        PathBuf::from("."),
        PathBuf::from("../docs/src"),
        PathBuf::from("../../docs/src"),
    ];

    for base in possible_paths {
        if let Ok(cwd) = std::env::current_dir() {
            let candidate = cwd.join(&base);
            if candidate.exists()
                && let Ok(entries) = std::fs::read_dir(&candidate)
            {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if !name_str.ends_with("_thesaurus.json") {
                        continue;
                    }
                    if !role_unknown && !thesaurus_file_matches_role(&name_str, role_name) {
                        continue;
                    }
                    return Some(candidate.join(&name));
                }
            }
        }
    }
    None
}

/// Resolve the role name to use for a search, respecting the --thesaurus short-circuit.
///
/// When `has_explicit_thesaurus` is `true` the caller already knows which thesaurus to load;
/// project role discovery must be skipped to avoid "multiple project roles found" errors in
/// directories that contain more than one `role-*.json` file (terraphim/terraphim-ai#2722).
///
/// `load_config_fn` is a closure that loads the project config; it is only called when
/// `has_explicit_thesaurus` is `false`, making the short-circuit branch allocation-free.
fn determine_role_name<F>(
    has_explicit_thesaurus: bool,
    explicit_role: Option<&str>,
    load_config_fn: &F,
) -> Result<String>
where
    F: Fn() -> Option<(std::path::PathBuf, terraphim_config::project::ProjectConfig)>,
{
    if has_explicit_thesaurus {
        return Ok(explicit_role.unwrap_or("default").to_string());
    }

    let project_config = load_config_fn();
    resolve_role_name(
        explicit_role,
        project_config.as_ref().map(|(_, config)| config),
    )
}

/// Build a thesaurus for the requested role.
///
/// Resolution order:
///   1. If `--thesaurus <path>` is provided, load it.
///   2. Otherwise try `find_default_thesaurus` (project config or filesystem heuristic).
///   3. Otherwise fall back to the user role configuration, resolving `--role` by
///      name or shortname and loading that role's compiled thesaurus or local
///      Markdown KG (Refs #405).
///   4. If none of the above succeeds, return an empty thesaurus so the CLI can fall back to
///      `fff-search` enhanced grep without a knowledge graph.
async fn resolve_thesaurus(
    role_name: &str,
    explicit: Option<&Path>,
    role_requested: bool,
) -> Result<Thesaurus> {
    if let Some(path) = explicit {
        let automata_path = AutomataPath::from_local(path);
        return terraphim_automata::load_thesaurus(&automata_path)
            .await
            .with_context(|| format!("Failed to load thesaurus from {:?}", path));
    }
    if let Some(path) = find_default_thesaurus(role_name, role_requested) {
        // A file that is not scoped to the requested role is a guess, and a
        // guess must never be silent (terraphim-clients#515).
        let scoped = thesaurus_file_matches_role(
            &path.file_name().unwrap_or_default().to_string_lossy(),
            role_name,
        );
        if scoped {
            tracing::debug!("Loaded thesaurus from project file {:?}", path);
        } else {
            tracing::info!(
                "Loaded thesaurus from project file {:?}, which is not scoped to role '{}'",
                path,
                role_name
            );
        }
        let automata_path = AutomataPath::from_local(&path);
        return terraphim_automata::load_thesaurus(&automata_path)
            .await
            .with_context(|| format!("Failed to load thesaurus from {:?}", path));
    }
    if let Some((thesaurus, source)) = thesaurus_from_user_role(role_name).await {
        tracing::info!(
            "Loaded {} thesaurus entries for role '{}' from {}",
            thesaurus.len(),
            role_name,
            source
        );
        return Ok(thesaurus);
    }
    Ok(Thesaurus::new(role_name.to_string()))
}

/// Path of the user role configuration, when one exists.
///
/// `TERRAPHIM_CONFIG` wins (same precedence as `terraphim_config`); otherwise
/// `${XDG_CONFIG_HOME:-$HOME/.config}/terraphim/embedded_config.json`.
fn user_config_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("TERRAPHIM_CONFIG") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }

    let config_home = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok()?;
    let candidate = config_home.join("terraphim").join("embedded_config.json");
    candidate.is_file().then_some(candidate)
}

/// Resolve `--role` against the user configuration.
///
/// Exact role name first, then case-insensitive shortname (the display name the
/// rest of Terraphim uses, e.g. "code-reviewer"), then case-insensitive name
/// ("Code Reviewer"). This is the same order `terraphim-agent` uses.
fn resolve_user_role<'a>(
    config: &'a terraphim_config::Config,
    query: &str,
) -> Option<&'a terraphim_config::Role> {
    if let Some(role) = config
        .roles
        .values()
        .find(|role| role.name.as_str() == query)
    {
        return Some(role);
    }
    config.roles.values().find(|role| {
        role.shortname
            .as_deref()
            .is_some_and(|shortname| shortname.eq_ignore_ascii_case(query))
            || role.name.as_str().eq_ignore_ascii_case(query)
    })
}

/// Load the thesaurus a user-configured role points at (Refs #405).
///
/// Prefers a local compiled automata file when the role names one, then
/// compiles the role's local Markdown KG in-process. Returns the source
/// description so the caller can log which path was used.
async fn thesaurus_from_user_role(role_name: &str) -> Option<(Thesaurus, String)> {
    let config_path = user_config_path()?;
    let config = match terraphim_config::Config::load_from_json_file(&config_path.to_string_lossy())
    {
        Ok(config) => config,
        Err(error) => {
            tracing::debug!("Could not load user role config {:?}: {error}", config_path);
            return None;
        }
    };

    let role = resolve_user_role(&config, role_name)?;
    let kg = role.kg.as_ref()?;

    if let Some(AutomataPath::Local(path)) = kg.automata_path.as_ref()
        && path.is_file()
        && let Ok(thesaurus) =
            terraphim_automata::load_thesaurus(&AutomataPath::from_local(path)).await
        && !thesaurus.is_empty()
    {
        return Some((
            thesaurus,
            format!(
                "role '{}' compiled automata at {}",
                role.name,
                path.display()
            ),
        ));
    }

    if let Some(local) = kg.knowledge_graph_local.as_ref()
        && let Some(thesaurus) = build_kg_thesaurus(role.name.as_str(), &local.path)
    {
        return Some((
            thesaurus,
            format!(
                "role '{}' local Markdown KG at {}",
                role.name,
                local.path.display()
            ),
        ));
    }

    None
}

const KG_SYNONYMS_DELIMITER: &str = "::";
const KG_SYNONYMS_KEYWORD: &str = "synonyms";

/// Every `.md` file under `dir`, recursively, sorted for deterministic concept
/// ids. Symlinks are skipped so a link cycle cannot hang the walk.
///
/// A user KG is often organized in subdirectories (`projects/<name>/`,
/// `publishing/<name>/`); a flat `read_dir` would silently drop most of the
/// vocabulary.
fn markdown_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];

    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                pending.push(path);
            } else if path.extension().map(|ext| ext == "md").unwrap_or(false) {
                files.push(path);
            }
        }
    }

    files.sort();
    files
}

/// Compile a Markdown knowledge graph directory into a thesaurus.
///
/// Same shape as `terraphim_agent`'s KG builder: each `.md` file is a concept
/// named by its stem (its heading is the display value) and `synonyms:: a, b`
/// lines add aliases. Pure Rust, so grep does not depend on `rg` or on the
/// persistence layer to share a role's vocabulary.
fn build_kg_thesaurus(role_name: &str, kg_dir: &Path) -> Option<Thesaurus> {
    if !kg_dir.is_dir() {
        return None;
    }

    let mut thesaurus = Thesaurus::new(role_name.to_string());
    let mut concept_id: u64 = 1;

    for path in markdown_files(kg_dir) {
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
            continue;
        };
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };

        let normalized = NormalizedTermValue::from(stem.to_lowercase());
        let concept =
            NormalizedTerm::new(concept_id, normalized.clone()).with_display_value(stem.clone());
        thesaurus.insert(normalized.clone(), concept);

        for line in content.lines() {
            let Some((keyword, synonyms)) = line.split_once(KG_SYNONYMS_DELIMITER) else {
                continue;
            };
            if keyword.trim().to_lowercase() != KG_SYNONYMS_KEYWORD {
                continue;
            }
            for synonym in synonyms.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let alias = NormalizedTermValue::new(synonym.to_string());
                let alias_term = NormalizedTerm::new(concept_id, normalized.clone())
                    .with_display_value(stem.clone());
                thesaurus.insert(alias, alias_term);
            }
        }

        concept_id += 1;
    }

    (!thesaurus.is_empty()).then_some(thesaurus)
}

/// Build an `LlmClient` for the requested role.
///
/// Resolution order:
///   1. If `--role-config <path>` is provided, deserialize a `terraphim_config::Role` from
///      that JSON file and feed it to `terraphim_service::llm::build_llm_from_role`.
///   2. Otherwise construct a minimal in-memory `Role` populated from environment variables
///      (`OPENROUTER_API_KEY`, `OPENROUTER_MODEL`, `OLLAMA_BASE_URL`, `OLLAMA_MODEL`).
///   3. Return `None` if neither source yields a usable LLM client. The grep stays usable in
///      search-only mode -- the LLM is only required when sufficiency falls below threshold.
///
/// `terraphim_service::llm::build_llm_from_role` is the public entry point: it owns the
/// precedence rules and decides internally whether to return a direct provider (Ollama /
/// OpenRouter / GenAi) or a `RouterBridgeLlmClient` based on `role.llm_router_enabled`.
/// Wiring this function rather than the bridge directly keeps grep aligned with how the
/// server, TUI, and RLM consume LLM clients.
#[cfg(feature = "llm")]
fn build_llm_for_role(
    role_name: &str,
    role_config_path: Option<&std::path::Path>,
) -> Option<Arc<dyn terraphim_service::llm::LlmClient>> {
    let role = match role_config_path {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(contents) => match serde_json::from_str::<terraphim_config::Role>(&contents) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("Failed to parse role config at {:?}: {}", path, e);
                    return None;
                }
            },
            Err(e) => {
                tracing::warn!("Failed to read role config at {:?}: {}", path, e);
                return None;
            }
        },
        None => {
            // Try project config (.terraphim/role-<name>.json) before env vars
            if let Some(dir) = discover_project_dir() {
                let role_file = dir.join(format!("role-{}.json", role_name));
                if role_file.is_file() {
                    tracing::info!("Using project role config: {:?}", role_file);
                    if let Ok(contents) = std::fs::read_to_string(&role_file)
                        && let Ok(r) = serde_json::from_str::<terraphim_config::Role>(&contents)
                    {
                        return terraphim_service::llm::build_llm_from_role(&r);
                    }
                }
            }

            // Prefer a long-timeout OpenRouter client built directly in grep so
            // slow LLM providers do not hit the shared 10-second API timeout.
            // This takes precedence over `role_from_env` because `OPENROUTER_API_KEY`
            // is the most common way to configure grep. If the direct client cannot
            // be built, fall back to `role_from_env` rather than disabling the LLM.
            if let Some(key) = std::env::var("OPENROUTER_API_KEY")
                .ok()
                .filter(|s| !s.is_empty())
            {
                let model = std::env::var("OPENROUTER_MODEL")
                    .unwrap_or_else(|_| "qwen/qwen3-coder:free".to_string());
                if model.ends_with(":free") {
                    tracing::warn!(
                        "Using free-tier default model `{}`. RLM prompts may contain \
                         repository content excerpts; verify the provider's data-handling \
                         terms are acceptable for your codebase.",
                        model
                    );
                }
                match openrouter_client::OpenRouterClient::new(&key, &model) {
                    Ok(client) => return Some(openrouter_client::into_llm_client(client)),
                    Err(e) => {
                        tracing::warn!(
                            "Failed to build direct OpenRouter client ({}); falling back to role_from_env",
                            e
                        );
                    }
                }
            }

            role_from_env(role_name)?
        }
    };

    terraphim_service::llm::build_llm_from_role(&role)
}

/// Construct a minimal `Role` from environment variables. Returns `None` when no LLM
/// credentials are visible -- the CLI then runs in search-only mode.
#[cfg(feature = "llm")]
fn role_from_env(role_name: &str) -> Option<terraphim_config::Role> {
    use serde_json::Value;

    let openrouter_key = std::env::var("OPENROUTER_API_KEY")
        .ok()
        .filter(|s| !s.is_empty());
    let ollama_url = std::env::var("OLLAMA_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty());

    if openrouter_key.is_none() && ollama_url.is_none() {
        return None;
    }

    let mut role = terraphim_config::Role::new(role_name);
    role.llm_enabled = true;

    if let Some(key) = openrouter_key {
        let model = std::env::var("OPENROUTER_MODEL")
            .unwrap_or_else(|_| "qwen/qwen3-coder:free".to_string());
        role.llm_api_key = Some(key);
        role.llm_model = Some(model.clone());
        role.extra.insert(
            "llm_provider".to_string(),
            Value::String("openrouter".to_string()),
        );
        role.extra
            .insert("llm_model".to_string(), Value::String(model));
    } else if let Some(url) = ollama_url {
        let model = std::env::var("OLLAMA_MODEL").unwrap_or_else(|_| "llama3.2:3b".to_string());
        role.llm_model = Some(model.clone());
        role.extra.insert(
            "llm_provider".to_string(),
            Value::String("ollama".to_string()),
        );
        role.extra
            .insert("ollama_base_url".to_string(), Value::String(url));
        role.extra
            .insert("ollama_model".to_string(), Value::String(model));
    }

    Some(role)
}

/// `--rule`: print what breaks the rule, and fail if anything does.
#[cfg(feature = "code-search")]
async fn run_rule(rule: &Path, paths: &[PathBuf]) -> Result<()> {
    let root = match paths {
        [] => Path::new("."),
        [root] => root,
        _ => anyhow::bail!("--rule checks one root; give a single --paths"),
    };
    let report = terraphim_grep::rule_check::check_rule(root, rule).await?;
    for finding in &report.new {
        eprintln!(
            "{}:{}: {}: {}",
            finding.path, finding.line, report.rule.message, finding.text
        );
    }
    for (count, path, line) in &report.stale {
        eprintln!("allow-list: stale entry ({count} more than found), remove it: {path}: {line}");
    }
    anyhow::ensure!(
        report.passed(),
        "{}: FAIL. {}",
        report.rule.name,
        report.rule.advice
    );
    println!(
        "{}: ok ({} allow-listed backlog lines)",
        report.rule.name, report.found
    );
    Ok(())
}

/// Without file search nothing would be found, so refuse rather than pass.
#[cfg(not(feature = "code-search"))]
async fn run_rule(_rule: &Path, _paths: &[PathBuf]) -> Result<()> {
    anyhow::bail!("--rule needs a build with the code-search feature")
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            // Usage errors exit 2 from clap; runtime/IO failures should not be
            // indistinguishable from "no match" (1), so they take 2 as well.
            std::process::ExitCode::from(2)
        }
    }
}

async fn run() -> Result<()> {
    init_tracing();

    // Self-update commands short-circuit before any search setup. Usage errors
    // and `--help` exit here with clap's own codes.
    let args = match decide(std::env::args_os()).unwrap_or_else(|error| error.exit()) {
        Action::Update(command) => return handle_update_command(command).await,
        Action::Search(args) => args,
    };

    if let Some(rule) = &args.rule {
        return run_rule(rule, &args.paths).await;
    }

    let query = args
        .query
        .as_deref()
        .context("missing search query; run `terraphim-grep --help` for usage")?;

    if let Some(folder) = &args.folder {
        let result = match &args.source {
            Some(source) => {
                terraphim_grep::search_folder_source(folder, source, query, args.max_results)?
            }
            None => terraphim_grep::search_folder(folder, query, args.max_results)?,
        };
        if args.json {
            println!("{}", serde_json::to_string_pretty(&result)?);
        } else if result.chunks.is_empty() {
            println!("No matching passages.");
        } else {
            for chunk in &result.chunks {
                println!(
                    "{}:{}: {}",
                    chunk.source,
                    chunk.line_start.unwrap_or_default(),
                    chunk.content
                );
            }
            if result.partial {
                eprintln!(
                    "Additional matching passages were omitted. Increase --max-results to see more."
                );
            }
        }
        return Ok(());
    }

    // Filename mode needs no thesaurus, role, or LLM: answer from the file
    // enumeration alone and return (#472).
    if args.files {
        let search_paths: Vec<PathBuf> = if args.paths.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            args.paths.clone()
        };
        let matches = terraphim_grep::search_file_names(query, &search_paths, args.max_results)
            .await
            .map_err(anyhow::Error::msg)?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&matches)?);
        } else {
            for entry in &matches {
                println!("{}", entry.path);
            }
        }
        if matches.is_empty() {
            std::process::exit(1);
        }
        return Ok(());
    }

    let options = GrepOptions {
        haystack: args.haystack.into(),
        context_lines: args.context,
        max_results: args.max_results,
        force_rlm: args.force_rlm,
        include_answer: args.answer,
    };

    // Determine role and thesaurus.
    // When --thesaurus is explicitly provided, skip project role discovery entirely.
    // Without this short-circuit, a multi-role project directory causes
    // "multiple project roles found" even though the thesaurus is already known.
    // See terraphim/terraphim-ai#2722.
    let role_requested = args.role.is_some();
    let role_name = determine_role_name(
        args.thesaurus.is_some(),
        args.role.as_deref(),
        &load_project_config,
    )?;

    // Load thesaurus, falling back to an empty one when no project thesaurus exists.
    // This lets terraphim-grep behave like an enhanced fff-search grep without a KG.
    let thesaurus =
        resolve_thesaurus(&role_name, args.thesaurus.as_deref(), role_requested).await?;
    if thesaurus.is_empty() {
        tracing::info!(
            "No thesaurus found for role '{}'; running in fff-search enhanced grep mode",
            role_name
        );
    } else {
        tracing::debug!("Loaded thesaurus with {} entries", thesaurus.len());
    }

    // Determine search paths
    let search_paths = if args.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        args.paths.clone()
    };

    // Create hybrid searcher
    let mut hybrid_searcher = HybridSearcher::new(role_name.clone(), thesaurus)
        .map_err(|e| anyhow::anyhow!("Failed to create hybrid searcher: {}", e))?;
    hybrid_searcher = hybrid_searcher.with_search_paths(search_paths);
    let hybrid_searcher = Arc::new(hybrid_searcher);

    // Create sufficiency judge
    let sufficiency_judge = SufficiencyJudge::default();
    let sufficiency_judge = Arc::new(sufficiency_judge);

    // Create TerraphimGrep and optionally attach an LLM client
    let terraphim_grep = TerraphimGrep::new(hybrid_searcher, sufficiency_judge);
    #[cfg(feature = "llm")]
    let llm_client = if args.search_only {
        tracing::debug!("--search-only: skipping LLM client setup");
        None
    } else {
        build_llm_for_role(&role_name, args.role_config.as_deref())
    };
    #[cfg(feature = "llm")]
    let terraphim_grep = match llm_client {
        Some(client) => {
            tracing::info!("LLM client wired: {}", client.name());
            let mut grep = terraphim_grep.with_llm_client(client.clone());
            if let Some(ref kg_path) = args.kg_path {
                let curation =
                    terraphim_grep::KgCurationRlm::new(client).with_kg_path(kg_path.clone());
                grep = grep.with_kg_curation(Arc::new(curation));
                tracing::info!("KG curation enabled, writing to {:?}", kg_path);
            }
            grep
        }
        None => {
            tracing::debug!(
                "No LLM client available -- running in search-only mode (set OPENROUTER_API_KEY \
                 or --role-config to enable RLM synthesis)"
            );
            terraphim_grep
        }
    };

    // Perform search
    let (result, truncation, matched_by) = if args.exact {
        terraphim_grep
            .search_with_truncation(query, options)
            .await
            .map(|(result, truncation)| (result, truncation, MatchedBy::Phrase))
    } else {
        terraphim_grep
            .search_phrase_or_question(query, options)
            .await
            .map(|found| (found.result, found.truncation, found.matched_by))
    }
    .context("Search failed")?;

    // Output results
    if args.json {
        let output = JsonOutput {
            result: &result,
            matched_by,
            truncated: truncation.truncated,
            matches_found: truncation.matches_found,
            matches_found_is_lower_bound: truncation.matches_found_is_lower_bound,
        };
        let json =
            serde_json::to_string_pretty(&output).context("Failed to serialize result to JSON")?;
        println!("{}", json);
    } else {
        print_results(&result);
        if matched_by == MatchedBy::Question {
            eprintln!("{}", question_notice(truncation));
        } else if truncation.truncated {
            eprintln!("{}", cut_notice(truncation));
        }
    }

    // ripgrep exit semantics (#450, pending the stable taxonomy in #181):
    // 0 = at least one chunk or a synthesised answer, 1 = no match. Usage and
    // IO errors keep clap's/anyhow's exit 2, so callers can branch without
    // parsing stdout.
    if result.chunks.is_empty() && result.answer.is_none() {
        std::process::exit(1);
    }

    Ok(())
}

/// The `--json` document: the result, then how it was found and whether it is
/// complete. `matches_found` counts lines for a phrase, passages for a question.
#[derive(serde::Serialize)]
struct JsonOutput<'a> {
    #[serde(flatten)]
    result: &'a GrepResult,
    matched_by: MatchedBy,
    truncated: bool,
    matches_found: usize,
    matches_found_is_lower_bound: bool,
}

/// Tells the reader of the text output that matching lines are missing from it.
fn cut_notice(truncation: SearchTruncation) -> String {
    let at_least = if truncation.matches_found_is_lower_bound {
        "at least "
    } else {
        ""
    };
    format!(
        "{} of {at_least}{} matching lines shown. Use -n to see more.",
        truncation.matches_returned, truncation.matches_found
    )
}

/// Tells the reader of the text output that the query was read as a question.
fn question_notice(truncation: SearchTruncation) -> String {
    format!(
        "No exact match. Showing {} of {} passages ranked for the words of the question. \
         Use --exact to turn this off.",
        truncation.matches_returned, truncation.matches_found
    )
}

fn print_results(result: &GrepResult) {
    println!("=== Terraphim Grep Results ===");
    println!();

    // Print stats
    println!(
        "Search latency: {}ms (RLM: {:?}ms)",
        result.stats.search_latency_ms, result.stats.rlm_latency_ms
    );
    println!("Chunks returned: {}", result.stats.chunks_returned);
    println!("KG hits: {}", result.stats.kg_hits);
    println!("Sufficiency: {:?}", result.sufficiency);
    println!("  {}", result.sufficiency_explanation);
    println!();

    // Print concepts
    if !result.concepts.is_empty() {
        println!("=== Knowledge Graph Concepts ===");
        for concept in &result.concepts {
            println!("  - {} (score: {:.2})", concept.name, concept.score);
        }
        println!();
    }

    // Print chunks
    if !result.chunks.is_empty() {
        println!("=== Retrieved Chunks ===");
        for (i, chunk) in result.chunks.iter().enumerate() {
            println!(
                "{}. {}:{}",
                i + 1,
                chunk.source,
                chunk
                    .line_start
                    .map_or_else(|| "?".to_string(), |l| l.to_string())
            );
            // The chunk already spans the requested context (see `-C`).
            println!(
                "   {}",
                chunk.content.lines().collect::<Vec<_>>().join("\n   ")
            );
            println!();
        }
    }

    // Name the files the size bound kept out of the search, so a missing match
    // in one of them is not mistaken for absence.
    if !result.skipped_files.is_empty() {
        println!(
            "=== Skipped: {} file(s) of 256 KiB or more, not searched ===",
            result.skipped_files.len()
        );
        for path in &result.skipped_files {
            println!("  - {path}");
        }
        println!();
    }

    // Print answer if present
    if let Some(ref answer) = result.answer {
        println!("=== Synthesised Answer ===");
        println!("{}", answer.answer);
        println!();
        if !answer.citations.is_empty() {
            println!("Citations:");
            for citation in &answer.citations {
                println!(
                    "  - {} (line {:?}): {}",
                    citation.source, citation.line, citation.excerpt
                );
            }
        }
    }
}

#[cfg(test)]
mod command_line_tests;

#[cfg(test)]
mod managed_mode_tests {
    use super::*;
    use terraphim_update::policy::{PackageManager, UpdatePolicy};

    fn package_managed_updater() -> TerraphimUpdater {
        let config = UpdaterConfig::new("terraphim-grep-managed-mode-test").with_policy(
            UpdatePolicy::PackageManaged {
                manager: PackageManager::Pacman,
                update_command: "sudo pacman -Syu".to_string(),
            },
        );
        TerraphimUpdater::new(config)
    }

    #[tokio::test]
    async fn classify_update_result_refuses_when_package_managed() {
        let updater = package_managed_updater();
        match classify_update_result(&updater).await {
            UpdateCommandOutcome::PackageManagedRefusal { message } => {
                assert!(
                    message.contains("sudo pacman -Syu"),
                    "refusal message missing update command: {message}"
                );
            }
            other => panic!("expected PackageManagedRefusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn check_update_returns_package_managed_status() {
        let updater = package_managed_updater();
        let status = updater.check_update().await.expect("check_update");
        assert!(status.to_string().contains("sudo pacman -Syu"));
    }

    /// Control: the fail-closed fallback in `classify_update_status` must
    /// not swallow the legacy, semver-stable variants -- only the unnamed
    /// ("new-to-this-crate") ones route through the refusal arm.
    /// A failed update check is a failure, not "no update available"
    /// (terraphim-clients#515).
    #[test]
    fn classify_update_status_reports_a_failed_check_as_a_failure() {
        let status =
            terraphim_update::UpdateStatus::Failed("GitHub API rate limit exceeded".to_string());
        match classify_update_status(status) {
            UpdateCommandOutcome::Failed { message } => {
                assert!(
                    message.contains("rate limit"),
                    "the failure message must be reported, got: {message}"
                );
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn classify_update_status_reports_up_to_date_as_applied() {
        let status = terraphim_update::UpdateStatus::UpToDate("1.2.3".to_string());
        match classify_update_status(status) {
            UpdateCommandOutcome::Applied(terraphim_update::UpdateStatus::UpToDate(version)) => {
                assert_eq!(version, "1.2.3");
            }
            other => panic!("expected Applied(UpToDate), got {other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use terraphim_config::project::ProjectConfig;

    fn minimal_role_json(name: &str) -> String {
        format!(
            r#"{{"shortname":"{}","name":"{}","relevance_function":"title-scorer","terraphim_it":false,"theme":"default","haystacks":[]}}"#,
            name, name
        )
    }

    fn multi_role_project_config() -> ProjectConfig {
        let mut config = ProjectConfig::default();
        config.roles.insert(
            "ai-engineer".to_string(),
            serde_json::from_str(&minimal_role_json("AI Engineer")).unwrap(),
        );
        config.roles.insert(
            "devops".to_string(),
            serde_json::from_str(&minimal_role_json("DevOps")).unwrap(),
        );
        config.roles.insert(
            "rust-engineer".to_string(),
            serde_json::from_str(&minimal_role_json("Rust Engineer")).unwrap(),
        );
        config
    }

    // Regression test: terraphim/terraphim-ai#2722
    // When --thesaurus is explicit, "multiple project roles found" must NOT be raised.
    #[test]
    fn explicit_thesaurus_bypasses_ambiguous_role_error() {
        let config = multi_role_project_config();
        // Sanity-check: without --thesaurus the multi-role config DOES error.
        assert!(
            config.resolve_role_name(None).is_err(),
            "prerequisite: multi-role config without explicit role must error"
        );

        // With explicit thesaurus: determine_role_name must succeed.
        let tmp = tempfile::TempDir::new().unwrap();
        let thesaurus_path = tmp.path().join("thesaurus-rust-engineer.json");
        fs::write(&thesaurus_path, "[]").unwrap();

        let result = determine_role_name(
            true, // has_explicit_thesaurus
            None, // no --role flag
            &|| None::<(std::path::PathBuf, ProjectConfig)>,
        );
        assert!(
            result.is_ok(),
            "explicit --thesaurus must bypass ambiguous-role error"
        );
        assert_eq!(result.unwrap(), "default");
    }

    #[test]
    fn explicit_thesaurus_with_role_uses_given_role() {
        let result = determine_role_name(true, Some("rust-engineer"), &|| {
            None::<(std::path::PathBuf, ProjectConfig)>
        });
        assert_eq!(result.unwrap(), "rust-engineer");
    }

    #[test]
    fn no_thesaurus_single_role_project_resolves() {
        let mut config = ProjectConfig::default();
        config.roles.insert(
            "devops".to_string(),
            serde_json::from_str(&minimal_role_json("DevOps")).unwrap(),
        );
        let tmp = tempfile::TempDir::new().unwrap();
        let dummy_path = tmp.path().to_path_buf();

        let result =
            determine_role_name(false, None, &|| Some((dummy_path.clone(), config.clone())));
        assert_eq!(result.unwrap(), "devops");
    }

    #[test]
    fn no_thesaurus_multi_role_project_errors() {
        let config = multi_role_project_config();
        let tmp = tempfile::TempDir::new().unwrap();
        let dummy_path = tmp.path().to_path_buf();

        let result =
            determine_role_name(false, None, &|| Some((dummy_path.clone(), config.clone())));
        assert!(
            result.is_err(),
            "without --thesaurus, ambiguous roles must still error"
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("multiple project roles found")
        );
    }

    #[test]
    fn thesaurus_candidates_include_matching_role_shortname() {
        let mut config = ProjectConfig::default();
        let mut role: terraphim_config::Role =
            serde_json::from_str(&minimal_role_json("Project Developer")).unwrap();
        role.shortname = Some("projdev".to_string());
        config.roles.insert("Project Developer".to_string(), role);

        let candidates = thesaurus_role_candidates("Project Developer", Some(&config));

        assert_eq!(
            candidates,
            vec!["Project Developer".to_string(), "projdev".to_string()]
        );
    }

    #[test]
    fn discover_project_thesaurus_returns_shortname_match() {
        let tmp = tempfile::TempDir::new().unwrap();
        let terraphim_dir = tmp.path().join(".terraphim");
        fs::create_dir(&terraphim_dir).unwrap();
        fs::write(
            terraphim_dir.join("config.json"),
            r#"{
              "roles": {
                "Project Developer": {
                  "shortname": "projdev",
                  "name": "Project Developer",
                  "relevance_function": "title-scorer",
                  "terraphim_it": false,
                  "theme": "default",
                  "haystacks": []
                }
              }
            }"#,
        )
        .unwrap();
        let expected = terraphim_dir.join("thesaurus-projdev.json");
        fs::write(&expected, "{}").unwrap();

        let actual = discover_project_thesaurus(&terraphim_dir, "Project Developer");

        assert_eq!(actual, Some(expected));
    }

    #[test]
    fn build_kg_thesaurus_reads_concepts_and_synonyms() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::write(
            tmp.path().join("code review.md"),
            "# Code review\n\nsynonyms:: rollback plan, regression risk\n",
        )
        .unwrap();
        // Non-Markdown files are ignored.
        fs::write(tmp.path().join("notes.txt"), "synonyms:: not a concept\n").unwrap();

        let thesaurus = build_kg_thesaurus("Code Reviewer", tmp.path()).expect("thesaurus");

        let concept = NormalizedTermValue::from("code review");
        assert!(
            thesaurus.get(&concept).is_some(),
            "the file stem must become a concept"
        );
        for alias in ["rollback plan", "regression risk"] {
            let alias = NormalizedTermValue::from(alias);
            let term = thesaurus.get(&alias).expect("synonym must be indexed");
            assert_eq!(
                term.value, concept,
                "a synonym must resolve to its concept's normalized term"
            );
        }
        assert!(thesaurus.get(&NormalizedTermValue::from("notes")).is_none());
    }

    #[test]
    fn build_kg_thesaurus_returns_none_for_missing_directory() {
        assert!(build_kg_thesaurus("role", Path::new("/nonexistent/kg")).is_none());
    }

    #[test]
    fn build_kg_thesaurus_reads_nested_directories() {
        let tmp = tempfile::TempDir::new().unwrap();
        let nested = tmp.path().join("projects/acme");
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            nested.join("deployment pipeline.md"),
            "# Deployment pipeline\n\nsynonyms:: release train\n",
        )
        .unwrap();

        let thesaurus = build_kg_thesaurus("role", tmp.path()).expect("thesaurus");

        assert!(
            thesaurus
                .get(&NormalizedTermValue::from("deployment pipeline"))
                .is_some(),
            "a concept below a subdirectory must be indexed"
        );
        assert!(
            thesaurus
                .get(&NormalizedTermValue::from("release train"))
                .is_some(),
            "its synonyms must be indexed too"
        );
    }

    #[test]
    fn resolve_user_role_prefers_name_then_shortname() {
        let config_json = r#"{
          "id": "Desktop",
          "global_shortcut": null,
          "roles": {
            "Code Reviewer": {
              "name": "Code Reviewer",
              "shortname": "code-reviewer",
              "relevance_function": "title-scorer",
              "terraphim_it": false,
              "theme": "default",
              "haystacks": []
            }
          },
          "default_role": "Code Reviewer",
          "selected_role": "Code Reviewer"
        }"#;
        let config: terraphim_config::Config = serde_json::from_str(config_json).unwrap();

        for query in ["Code Reviewer", "code-reviewer", "CODE REVIEWER"] {
            let role = resolve_user_role(&config, query).expect("role resolves");
            assert_eq!(role.name.as_str(), "Code Reviewer", "query {query:?}");
        }
        assert!(resolve_user_role(&config, "unknown").is_none());
    }
}
