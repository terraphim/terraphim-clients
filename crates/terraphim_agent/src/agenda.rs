//! Device-local agenda shared with Desktop through the CLI's JSON interface.
use std::path::PathBuf;
use std::time::Duration;

use crate::{CommandOutputConfig, print_json_output, robot};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use jiff::{
    Timestamp,
    civil::{Date, DateTime},
    tz::TimeZone,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Subcommand)]
pub(crate) enum AgendaCommand {
    /// List reservations on a day or across seven days in a named time zone.
    List(Window),
    /// Show every reservation for this stable task key in its original zone.
    Task {
        #[arg(long)]
        task: String,
    },
    /// Create a reservation for a canonical issue URL or Desktop block key.
    Reserve {
        #[arg(long)]
        task: String,
        #[arg(long)]
        title: String,
        /// Reuse this client-generated slot ID when retrying a create.
        #[arg(long)]
        id: Option<String>,
        #[command(flatten)]
        time: Schedule,
    },
    /// Reschedule a reservation using the revision returned by list.
    Move {
        id: String,
        #[arg(long)]
        revision: i64,
        #[command(flatten)]
        time: Schedule,
    },
    /// Cancel a reservation. The referenced task and planning horizon are untouched.
    Cancel {
        id: String,
        #[arg(long)]
        revision: i64,
    },
}

#[derive(Debug, Args)]
pub(crate) struct Window {
    /// First calendar day (YYYY-MM-DD). Defaults to today in the viewing zone.
    #[arg(long)]
    day: Option<Date>,
    /// Use 1 for a day or 7 for a week.
    #[arg(long, default_value_t = 1)]
    days: u8,
    /// IANA viewing zone. Defaults to the device zone.
    #[arg(long)]
    zone: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct Schedule {
    /// Wall time YYYY-MM-DDTHH:MM. Supply an offset for a repeated hour.
    #[arg(long)]
    start: String,
    /// Named IANA zone, for example Europe/London.
    #[arg(long)]
    zone: String,
    /// Elapsed minutes, including across a clock change.
    #[arg(long, default_value_t = 30)]
    minutes: u32,
    /// Preview the proposed time and any overlaps without writing.
    #[arg(long)]
    check: bool,
    /// Confirm the exact overlapping reservations returned by --check.
    #[arg(long)]
    accept_overlap: Option<String>,
}

#[derive(Debug, Serialize)]
struct Slot {
    id: String,
    task: String,
    title: String,
    zone: String,
    start: String,
    local_start: String,
    end: String,
    minutes: u32,
    revision: i64,
    #[serde(skip)]
    instant: i64,
}

#[derive(Serialize)]
struct Agenda {
    state: &'static str,
    slots: Vec<Slot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    day: Option<String>,
    zone: String,
}

fn db_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("TERRAPHIM_AGENDA_DB") {
        ensure!(
            PathBuf::from(&path).is_absolute(),
            "TERRAPHIM_AGENDA_DB must be an absolute path"
        );
        return Ok(path.into());
    }
    Ok(dirs::data_local_dir()
        .context("Cannot locate local data directory")?
        .join("terraphim")
        .join("planner")
        .join("agenda.sqlite3"))
}

fn database() -> Result<Connection> {
    let path = db_path()?;
    let dir = path.parent().context("Missing agenda directory")?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS reservations(
        id TEXT PRIMARY KEY NOT NULL, task TEXT NOT NULL, title TEXT NOT NULL,
        zone TEXT NOT NULL, start INTEGER NOT NULL, minutes INTEGER NOT NULL,
        revision INTEGER NOT NULL, cancelled INTEGER NOT NULL DEFAULT 0
    ); CREATE INDEX IF NOT EXISTS agenda_starts ON reservations(start) WHERE cancelled=0;",
    )?;
    Ok(db)
}

fn timezone(name: &str) -> Result<TimeZone> {
    TimeZone::get(name).with_context(|| format!("Unknown time zone {name}"))
}

fn instant(time: &Schedule) -> Result<i64> {
    ensure!(
        (1..=10080).contains(&time.minutes),
        "Choose between 1 and 10080 minutes"
    );
    let zone = timezone(&time.zone)?;
    if let Ok(timestamp) = time.start.parse::<Timestamp>() {
        // Verify the explicitly provided wall time matches the offset observed in this zone.
        let local = zone.to_datetime(timestamp);
        let m = time
            .start
            .get(..16)
            .context("Enter YYYY-MM-DDTHH:MM with an optional offset")?;
        ensure!(
            local.strftime("%Y-%m-%dT%H:%M").to_string() == m,
            "The offset does not match {} at that local time",
            time.zone
        );
        return Ok(timestamp.as_second());
    }
    let wall = time
        .start
        .parse::<DateTime>()
        .context("Enter YYYY-MM-DDTHH:MM")?;
    Ok(zone.to_ambiguous_zoned(wall).unambiguous()
       .context("That time is missing or repeated in the named zone. Choose a different time, or specify a valid offset for a repeated hour")?.timestamp().as_second())
}

fn display_time(second: i64, zone: &TimeZone) -> Result<String> {
    Ok(Timestamp::from_second(second)?
        .to_zoned(zone.clone())
        .strftime("%Y-%m-%dT%H:%M:%S%:z")
        .to_string())
}

const COLUMNS: &str = "id, task, title, zone, start, minutes, revision";

fn slots(
    db: &Connection,
    from: i64,
    until: i64,
    except: &str,
    view: Option<&TimeZone>,
    task: Option<&str>,
) -> Result<Vec<Slot>> {
    let mut stmt = db.prepare(&format!(
        "SELECT {COLUMNS} FROM reservations
         WHERE cancelled=0 AND start < ?2 AND start + minutes*60 > ?1
               AND id != ?3 AND (?4 IS NULL OR task=?4)
         ORDER BY start, id"
    ))?;
    let mut rows = stmt.query(params![from, until, except, task])?;
    let mut slots = Vec::new();
    while let Some(row) = rows.next()? {
        let zone: String = row.get(3)?;
        let tz = match view {
            Some(z) => z.clone(),
            None => timezone(&zone)?,
        };
        let instant = row.get(4)?;
        let minutes: u32 = row.get(5)?;
        slots.push(Slot {
            id: row.get(0)?,
            task: row.get(1)?,
            title: row.get(2)?,
            local_start: display_time(instant, &timezone(&zone)?)?,
            zone,
            start: display_time(instant, &tz)?,
            end: display_time(instant + i64::from(minutes) * 60, &tz)?,
            minutes,
            revision: row.get(6)?,
            instant,
        });
    }
    Ok(slots)
}

fn list(db: &Connection, filter: &Window) -> Result<Agenda> {
    ensure!(matches!(filter.days, 1 | 7), "Choose 1 or 7 days");
    let zone = match &filter.zone {
        Some(v) => timezone(v)?,
        None => TimeZone::system(),
    };
    let day = filter
        .day
        .unwrap_or_else(|| Timestamp::now().to_zoned(zone.clone()).date());
    let end = day.checked_add(jiff::Span::new().days(i64::from(filter.days)))?;
    let from = day.to_zoned(zone.clone())?.timestamp().as_second();
    let until = end.to_zoned(zone.clone())?.timestamp().as_second();
    Ok(Agenda {
        state: "agenda",
        slots: slots(db, from, until, "", Some(&zone), None)?,
        confirmation: None,
        day: Some(day.to_string()),
        zone: zone.iana_name().unwrap_or("UTC").to_owned(),
    })
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn change(db: &mut Connection, cmd: &AgendaCommand) -> Result<Agenda> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (id, task, title, time, revision) = match cmd {
        AgendaCommand::Reserve {
            id,
            task,
            title,
            time,
        } => {
            ensure!(
                valid_text(task, 8192) && valid_text(title, 2048),
                "A task key and title are required"
            );
            let id = id.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
            ensure!(
                !id.is_empty()
                    && id.len() <= 80
                    && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "Invalid slot ID"
            );
            (id, task.clone(), title.clone(), time, 1)
        }
        AgendaCommand::Move { id, revision, .. } | AgendaCommand::Cancel { id, revision } => {
            let (task, title, actual): (String, String, i64) = tx
                .query_row(
                    "SELECT task,title,revision FROM reservations WHERE id=? AND cancelled=0",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .context("Reservation no longer exists; refresh the agenda")?;
            ensure!(
                *revision == actual,
                "Reservation was changed; refresh the agenda"
            );
            if let AgendaCommand::Move { time, .. } = cmd {
                (id.clone(), task, title, time, actual + 1)
            } else {
                tx.execute(
                    "UPDATE reservations SET cancelled=1, revision=revision+1 WHERE id=?",
                    [id],
                )?;
                tx.commit()?;
                return Ok(Agenda {
                    state: "cancelled",
                    slots: vec![],
                    confirmation: None,
                    day: None,
                    zone: String::new(),
                });
            }
        }
        AgendaCommand::Task { .. } | AgendaCommand::List(_) => {
            unreachable!("list is read separately")
        }
    };
    let at = instant(time)?;
    let end = at
        .checked_add(i64::from(time.minutes) * 60)
        .context("End time out of range")?;
    let tz = timezone(&time.zone)?;
    let item = Slot {
        id,
        task,
        title,
        zone: time.zone.clone(),
        local_start: display_time(at, &tz)?,
        start: display_time(at, &tz)?,
        end: display_time(end, &tz)?,
        minutes: time.minutes,
        revision,
        instant: at,
    };
    if revision == 1 {
        let existing=tx.query_row("SELECT task,title,zone,start,minutes,revision,cancelled FROM reservations WHERE id=?",[&item.id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,u32>(4)?,r.get::<_,i64>(5)?,r.get::<_,bool>(6)?))).optional()?;
        if let Some((task, title, zone, start, minutes, rev, cancelled)) = existing {
            ensure!(
                !cancelled
                    && rev == 1
                    && task == item.task
                    && title == item.title
                    && zone == item.zone
                    && start == at
                    && minutes == item.minutes,
                "Slot ID already used for another reservation"
            );
            return Ok(Agenda {
                state: "saved",
                slots: vec![item],
                confirmation: None,
                day: None,
                zone: time.zone.clone(),
            });
        }
    }
    let overlaps = slots(&tx, at, end, &item.id, None, None)?;
    let confirmation = (!overlaps.is_empty()).then(|| {
        overlaps
            .iter()
            .map(|s| format!("{}@{}", s.id, s.revision))
            .collect::<Vec<_>>()
            .join(",")
    });
    if time.check {
        return Ok(Agenda {
            state: "preview",
            slots: overlaps,
            confirmation,
            day: None,
            zone: time.zone.clone(),
        });
    }
    ensure!(
        confirmation.is_none() || confirmation == time.accept_overlap,
        "Overlapping reservations changed or need confirmation. Preview with --check, then supply --accept-overlap {}",
        confirmation.as_deref().unwrap_or("")
    );
    if revision == 1 {
        tx.execute("INSERT INTO reservations(id,task,title,zone,start,minutes,revision) VALUES (?,?,?,?,?,?,1)",params![item.id,item.task,item.title,item.zone,item.instant,item.minutes])?;
    } else {
        tx.execute(
            "UPDATE reservations SET zone=?,start=?,minutes=?,revision=? WHERE id=?",
            params![
                item.zone,
                item.instant,
                item.minutes,
                item.revision,
                item.id
            ],
        )?;
    }
    tx.commit()?;
    Ok(Agenda {
        state: "saved",
        slots: vec![item],
        confirmation: None,
        day: None,
        zone: time.zone.clone(),
    })
}

pub(crate) fn run(command: Option<&AgendaCommand>, output: CommandOutputConfig) -> Result<()> {
    let mut db = database()?;
    let agenda = match command {
        None => list(&db, &Window::default())?,
        Some(AgendaCommand::List(filter)) => list(&db, filter)?,
        Some(AgendaCommand::Task { task }) => Agenda {
            state: "agenda",
            slots: slots(&db, i64::MIN, i64::MAX, "", None, Some(task))?,
            confirmation: None,
            day: None,
            zone: String::new(),
        },
        Some(cmd) => change(&mut db, cmd)?,
    };
    if output.is_machine_readable() {
        return print_json_output(
            &robot::RobotResponse::success(agenda, robot::ResponseMeta::new("agenda")),
            output.mode,
        );
    }
    if let Some(day) = &agenda.day {
        println!("{day} ({})", agenda.zone);
    }
    match agenda.state {
        "cancelled" => println!("Reservation cancelled."),
        "preview" if agenda.slots.is_empty() => println!("No overlapping reservations."),
        "preview" => println!("Overlapping reservations:"),
        "agenda" if agenda.slots.is_empty() => println!("No reservations."),
        _ => (),
    }
    for s in agenda.slots {
        println!(
            "{} – {}  {}  [{}]  {} (revision {})",
            s.start, s.end, s.title, s.task, s.id, s.revision
        );
    }
    if let Some(token) = agenda.confirmation {
        println!("Confirm with --accept-overlap {token}");
    }
    Ok(())
}
impl Default for Window {
    fn default() -> Self {
        Self {
            days: 1,
            day: None,
            zone: None,
        }
    }
}
