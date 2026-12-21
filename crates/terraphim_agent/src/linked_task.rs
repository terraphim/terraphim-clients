use anyhow::{Context, Result, bail, ensure};
use cap_std::{ambient_authority, fs::Dir};
use clap::{Args as ClapArgs, Subcommand};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};
use ulid::Ulid;
use url::Url;

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Existing notes workspace
    #[arg(long)]
    workspace: PathBuf,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Append one task; pass the same ID when retrying
    Capture {
        #[arg(long)]
        destination: PathBuf,
        #[arg(long)]
        title: String,
        #[arg(long)]
        quotation: String,
        #[arg(long)]
        source_url: String,
        /// A message permalink or a link to the whole page
        #[arg(long, default_value = "page", value_parser = ["page","message"])]
        source_kind: String,
        #[arg(long, default_value = "")]
        context: String,
        /// An already-created tracker issue to link
        #[arg(long)]
        tracker_url: Option<String>,
        /// Reuse a capture's ULID for a retry; omit for a new capture
        #[arg(long)]
        id: Option<String>,
    },
    /// Show the quotation, source and tracker for a saved capture
    Show { id: String },
    /// List the most recent captures in this workspace
    List,
    /// Desktop transport: read one JSON operation from standard input
    #[command(hide = true)]
    Request,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Draft {
    id: String,
    destination: PathBuf,
    title: String,
    quotation: String,
    source_url: String,
    source_kind: String,
    #[serde(default)]
    context: String,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    connection: Option<String>,
    #[serde(default)]
    tracker_url: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    Save {
        draft: Draft,
    },
    Attach {
        id: String,
        token: String,
        url: String,
    },
    Release {
        id: String,
        token: String,
    },
    /// A human confirmed the result of an uncertain external issue creation.
    Recover {
        draft: Draft,
        url: String,
    },
    Show {
        id: String,
    },
    List,
}

fn web_url(value: &str) -> Result<()> {
    let url = Url::parse(value).context("Enter an absolute HTTP or HTTPS link")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && value.len() <= 4096
            && !value
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || "<>\\".contains(c)),
        "Enter a valid HTTP or HTTPS link without credentials"
    );
    Ok(())
}

fn valid_id(id: &str) -> Result<()> {
    ensure!(
        Ulid::from_string(id).is_ok_and(|u| u.to_string() == id),
        "Invalid capture ID"
    );
    Ok(())
}

fn validate(root: &Path, draft: &mut Draft) -> Result<()> {
    valid_id(&draft.id)?;
    web_url(&draft.source_url)?;
    if let Some(url) = &draft.tracker_url {
        web_url(url)?;
    }
    ensure!(
        matches!(draft.source_kind.as_str(), "page" | "message"),
        "Choose a page link or a message permalink"
    );
    draft.title = draft.title.trim().to_owned();
    ensure!(
        !draft.title.is_empty()
            && draft.title.len() <= 400
            && !draft.title.chars().any(char::is_control),
        "Enter a single-line task title (up to 400 bytes)"
    );
    ensure!(
        !draft.quotation.trim().is_empty()
            && draft.quotation.len() <= 8192
            && !draft
                .quotation
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')),
        "Choose a quotation of up to 8192 bytes"
    );
    draft.context = draft.context.trim().trim_start_matches('#').to_owned();
    ensure!(
        draft.context.len() <= 100
            && (draft.context.is_empty()
                || draft
                    .context
                    .starts_with(|c: char| c.is_alphanumeric() || c == '_')
                    && draft
                        .context
                        .chars()
                        .all(|c| c.is_alphanumeric() || "_-/".contains(c))),
        "Choose a single context tag"
    );
    ensure!(
        draft.repository.is_some() == draft.connection.is_some()
            && !(draft.repository.is_some() && draft.tracker_url.is_some()),
        "Invalid tracker configuration"
    );
    if let Some(v) = &draft.repository {
        ensure!(
            !v.trim().is_empty() && v.len() <= 200 && !v.chars().any(char::is_control),
            "Invalid repository"
        );
    }
    if let Some(v) = &draft.connection {
        ensure!(v.len() <= 2048 && !v.is_empty(), "Invalid connection");
    }
    let rel = if draft.destination.is_absolute() {
        draft
            .destination
            .strip_prefix(root)
            .context("Choose a note inside the workspace")?
    } else {
        &draft.destination
    };
    ensure!(rel.components().all(|c| matches!(c,Component::Normal(n) if n.to_str().is_some_and(|s| !s.starts_with('.') && s!="node_modules" && !s.chars().any(char::is_control)))) &&
        rel.extension().and_then(|s| s.to_str()).is_some_and(|s| ["md","markdown","mdown"].contains(&s.to_ascii_lowercase().as_str())), "Choose an existing Markdown note inside the workspace");
    draft.destination = rel.to_owned();
    Ok(())
}

fn escape_text(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if "\\[]*_\u{0060}<>!#|~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn block(d: &Draft, tracker: Option<&str>, newline: &str) -> String {
    let mut line = format!(
        "- [ ] <!-- terraphim:block-id:{} --> {}",
        d.id,
        escape_text(&d.title)
    );
    if !d.context.is_empty() {
        line.push_str(" #");
        line.push_str(&d.context);
    }
    if let Some(url) = tracker {
        line.push_str(&format!(" [Tracker](<{url}>)"));
    }
    let label = if d.source_kind == "message" {
        "Source message"
    } else {
        "Source page"
    };
    line.push_str(&format!(
        "{newline}{newline}> [{label}](<{}>){newline}",
        d.source_url
    ));
    for q in d
        .quotation
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
    {
        line.push_str("> ");
        line.push_str(&escape_text(q));
        line.push_str(newline);
    }
    line
}

/// A retained directory capability confines every note open, including symlink races.
fn note(root: &Dir, rel: &Path) -> Result<fs::File> {
    let mut at = PathBuf::new();
    for c in rel.components() {
        at.push(c);
        ensure!(
            !root.symlink_metadata(&at)?.file_type().is_symlink(),
            "Choose a note without symbolic links"
        );
    }
    ensure!(
        root.metadata(rel)?.is_file(),
        "Choose an existing Markdown file"
    );
    let f = root
        .open_with(rel, cap_std::fs::OpenOptions::new().read(true).append(true))?
        .into_std();
    ensure!(f.metadata()?.is_file(), "Choose a regular Markdown note");
    Ok(f)
}

/// The byte count and digest identify the original contents even if a crash
/// left the note ending in only part of a UTF-8 character in our quotation.
#[derive(Serialize, Deserialize)]
struct AppendPlan {
    offset: usize,
    digest: String,
    separator: String,
    crlf: bool,
}

fn note_bytes(file: &mut fs::File) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(1_048_577).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1_048_576,
        "Note exceeds the workspace task index limit"
    );
    Ok(bytes)
}

impl AppendPlan {
    fn prepare(source: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(source).context("The destination note is not UTF-8")?;
        let crlf = text.contains("\r\n");
        let newline = if crlf { "\r\n" } else { "\n" };
        let separator = if text.is_empty() {
            String::new()
        } else if text.ends_with('\n') {
            newline.to_owned()
        } else {
            newline.repeat(2)
        };
        Ok(Self {
            offset: source.len(),
            digest: format!("{:x}", Sha256::digest(source)),
            crlf,
            separator,
        })
    }

    fn remaining(&self, bytes: &[u8], addition: &[u8]) -> Option<Vec<u8>> {
        let (prefix, appended) = bytes.split_at_checked(self.offset)?;
        if format!("{:x}", Sha256::digest(prefix)) != self.digest {
            return None;
        }
        addition.strip_prefix(appended).map(<[u8]>::to_vec)
    }
}

struct Store {
    db: Connection,
    root: PathBuf,
    dir: Dir,
}

impl Store {
    fn open(path: &Path) -> Result<Self> {
        let root = path
            .canonicalize()
            .context("Choose an existing workspace folder")?;
        ensure!(
            root.parent().is_some() && !dirs::home_dir().is_some_and(|p| p.starts_with(&root)),
            "Choose a specific notes workspace"
        );
        let dir = Dir::open_ambient_dir(&root, ambient_authority())?;
        let local = dirs::data_local_dir()
            .context("Missing personal data directory")?
            .join("terraphim")
            .join("linked-tasks");
        fs::create_dir_all(&local)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&local, fs::Permissions::from_mode(0o700))?;
        }
        let mut db = Connection::open(local.join("receipts.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(8))?;
        // The first development store predates resumable appends. Inspect and
        // upgrade it under the writer lock, preserving claims and tracker URLs.
        let migration = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        migration.execute_batch(
            "CREATE TABLE IF NOT EXISTS captures (
                workspace TEXT NOT NULL, id TEXT PRIMARY KEY NOT NULL,
                draft TEXT NOT NULL, tracker TEXT, claim TEXT,
                saved INTEGER NOT NULL DEFAULT 0, plan TEXT
            )",
        )?;
        let has_plan: bool = migration.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('captures') WHERE name='plan')",
            [],
            |row| row.get(0),
        )?;
        if !has_plan {
            migration.execute_batch("ALTER TABLE captures ADD COLUMN plan TEXT")?;
        }
        migration.commit()?;
        Ok(Self { db, root, dir })
    }

    fn request(&mut self, req: Request) -> Result<Value> {
        let workspace = self.root.to_str().context("Workspace path is not UTF-8")?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if matches!(req, Request::List) {
            let mut stmt=tx.prepare("SELECT draft,tracker,saved FROM captures WHERE workspace=?1 ORDER BY id DESC LIMIT 1000")?;
            let mut records = Vec::new();
            let mut rows = stmt.query([workspace])?;
            while let Some(r) = rows.next()? {
                let d: Draft = serde_json::from_str(&r.get::<_, String>(0)?)?;
                records.push(receipt(&self.root, &d, r.get(1)?, r.get(2)?));
            }
            return Ok(json!(records));
        }
        let id = match &req {
            Request::Save { draft } | Request::Recover { draft, .. } => &draft.id,
            Request::Attach { id, .. } | Request::Release { id, .. } | Request::Show { id } => id,
            Request::List => unreachable!(),
        }
        .clone();
        valid_id(&id)?;
        let row = tx
            .query_row(
                "SELECT draft,tracker,claim,saved FROM captures WHERE workspace=?1 AND id=?2",
                params![workspace, id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, bool>(3)?,
                    ))
                },
            )
            .optional()?;
        let (draft, mut tracker, mut claim, saved) = match row {
            Some((text, tracker, claim, saved)) => {
                let original: Draft = serde_json::from_str(&text)?;
                if let Request::Save { draft } | Request::Recover { draft, .. } = &req {
                    let mut draft = draft.clone();
                    validate(&self.root, &mut draft)?;
                    ensure!(
                        draft == original,
                        "This capture ID already belongs to another draft"
                    );
                }
                (original, tracker, claim, saved)
            }
            None => {
                let Request::Save { draft } = &req else {
                    bail!("Unknown capture in this workspace")
                };
                // Older stores keyed rows by workspace AND capture ID. Never
                // start a second issue if a different workspace owns this ID.
                let exists: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM captures WHERE id=?1)",
                    [&id],
                    |row| row.get(0),
                )?;
                ensure!(
                    !exists,
                    "This capture ID already belongs to another workspace"
                );
                let mut d = draft.clone();
                validate(&self.root, &mut d)?;
                note(&self.dir, &d.destination).context("Open the destination note")?;
                tx.execute(
                    "INSERT INTO captures(workspace,id,draft,tracker) VALUES(?1,?2,?3,?4)",
                    params![workspace, id, serde_json::to_string(&d)?, d.tracker_url],
                )?;
                let link = d.tracker_url.clone();
                (d, link, None, false)
            }
        };
        if saved || matches!(req, Request::Show { .. }) {
            return Ok(receipt(&self.root, &draft, tracker, saved));
        }
        if let Request::Attach { token, .. } | Request::Release { token, .. } = &req {
            ensure!(
                claim.as_ref() == Some(token),
                "Another capture operation owns this tracker request"
            );
        }
        match req {
            Request::Release { .. } => {
                tx.execute(
                    "UPDATE captures SET claim=NULL WHERE workspace=?1 AND id=?2",
                    params![workspace, id],
                )?;
                tx.commit()?;
                return Ok(receipt(&self.root, &draft, tracker, false));
            }
            Request::Recover { url, .. } | Request::Attach { url, .. } => {
                web_url(&url)?;
                ensure!(
                    claim.is_some() && tracker.is_none(),
                    "There is no uncertain tracker creation to resolve"
                );
                tx.execute(
                    "UPDATE captures SET tracker=?3,claim=NULL WHERE workspace=?1 AND id=?2",
                    params![workspace, id, url],
                )?;
                tracker = Some(url);
                tx.commit()?; // The remote receipt must survive a failed or interrupted note append.
                return Ok(receipt(&self.root, &draft, tracker, false));
            }
            _ => {}
        }
        if draft.repository.is_some() && tracker.is_none() {
            let owned = claim.is_none();
            if owned {
                claim = Some(uuid::Uuid::new_v4().to_string());
                tx.execute(
                    "UPDATE captures SET claim=?3 WHERE workspace=?1 AND id=?2",
                    params![workspace, id, claim],
                )?;
            }
            tx.commit()?;
            return Ok(if owned {
                json!({"status":"createTracker","token":claim})
            } else {
                json!({"status":"trackerPending"})
            });
        }
        let mut file = note(&self.dir, &draft.destination).context("Open the destination note")?;
        let bytes = note_bytes(&mut file)?;
        let raw: Option<String> = tx.query_row(
            "SELECT plan FROM captures WHERE workspace=?1 AND id=?2",
            params![workspace, id],
            |r| r.get(0),
        )?;
        let previous = raw
            .as_deref()
            .map(serde_json::from_str::<AppendPlan>)
            .transpose()?;
        let remaining = previous.as_ref().and_then(|plan| {
            let newline = if plan.crlf { "\r\n" } else { "\n" };
            let addition = plan.separator.clone() + &block(&draft, tracker.as_deref(), newline);
            plan.remaining(&bytes, addition.as_bytes())
        });
        if let Some(remaining) = remaining {
            ensure!(
                bytes.len() + remaining.len() <= 1_048_576,
                "Adding the task would exceed the workspace task index limit"
            );
            file.write_all(&remaining)?;
            file.sync_data()?;
        } else {
            let text = std::str::from_utf8(&bytes)
                .context("The note changed during capture and is not UTF-8")?;
            let marker = format!("<!-- terraphim:block-id:{} -->", draft.id);
            if text.contains(&marker) {
                let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
                ensure!(
                    text.contains(&block(&draft, tracker.as_deref(), newline)),
                    "An existing task uses this capture ID with different contents"
                );
            } else {
                let plan = serde_json::to_string(&AppendPlan::prepare(&bytes)?)?;
                tx.execute(
                    "UPDATE captures SET plan=?3 WHERE workspace=?1 AND id=?2",
                    params![workspace, id, plan],
                )?;
                tx.commit()?;
                // The plan is durable before a single note byte changes. A crash
                // here or during the write replays the remaining suffix.
                return Ok(serde_json::Value::Null);
            }
        }
        tx.execute(
            "UPDATE captures SET saved=1 WHERE workspace=?1 AND id=?2",
            params![workspace, id],
        )?;
        tx.commit()?;
        Ok(receipt(&self.root, &draft, tracker, true))
    }
}

fn receipt(root: &Path, d: &Draft, tracker: Option<String>, saved: bool) -> Value {
    json!({
        "id": d.id, "title": d.title, "quotation": d.quotation,
        "sourceUrl": d.source_url, "sourceKind": d.source_kind, "context": d.context,
        "destination": root.join(&d.destination), "trackerUrl": tracker,
        "status": if saved { "saved" } else { "pending" },
    })
}

pub(crate) fn run(args: &Args, machine: bool) -> Result<()> {
    let request = match &args.action {
        Action::Request => {
            let mut bytes = Vec::new();
            std::io::stdin().take(32_769).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 32_768, "Capture request too large");
            serde_json::from_slice(&bytes)?
        }
        Action::Show { id } => Request::Show { id: id.clone() },
        Action::List => Request::List,
        Action::Capture {
            destination,
            title,
            quotation,
            source_url,
            source_kind,
            context,
            tracker_url,
            id,
        } => Request::Save {
            draft: Draft {
                id: id.clone().unwrap_or_else(|| Ulid::new().to_string()),
                destination: destination.clone(),
                title: title.clone(),
                quotation: quotation.clone(),
                source_url: source_url.clone(),
                source_kind: source_kind.clone(),
                context: context.clone(),
                repository: None,
                connection: None,
                tracker_url: tracker_url.clone(),
            },
        },
    };
    let mut store = Store::open(&args.workspace)?;
    let mut value = store.request(request.clone())?;
    // A new baseline is necessary if another editor changed the note while
    // preparing the append. Yield the transaction and recheck it before writing.
    for _ in 0..3 {
        if !value.is_null() {
            break;
        }
        value = store.request(request.clone())?;
    }
    ensure!(
        !value.is_null(),
        "The note continues to change; retry the capture"
    );
    if machine || matches!(args.action, Action::Request) {
        println!("{}", serde_json::to_string(&value)?);
    } else {
        let items = value
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(&value));
        for item in items {
            println!(
                "{}  {}  [{}]",
                item["id"].as_str().unwrap_or(""),
                item["title"].as_str().unwrap_or(""),
                item["status"].as_str().unwrap_or("")
            );
            println!(
                "  {}\n  {}\n  {}",
                item["quotation"].as_str().unwrap_or(""),
                item["sourceUrl"].as_str().unwrap_or(""),
                item["destination"].as_str().unwrap_or("")
            );
            if let Some(url) = item["trackerUrl"].as_str() {
                println!("  {url}");
            }
        }
    }
    Ok(())
}
