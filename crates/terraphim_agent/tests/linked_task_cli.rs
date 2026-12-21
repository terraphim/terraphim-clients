//! Exercise the installed command protocol across independent operating-system processes.
#[path = "support/host_isolation.rs"]
mod host_isolation;

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
};
use tempfile::TempDir;
use ulid::Ulid;

struct Fixture {
    _home: TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("notes");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("tasks.md"), "# Notes\r\n").unwrap();
        Self {
            _home: home,
            root: root.canonicalize().unwrap(),
        }
    }
    fn command(&self) -> Command {
        let mut c = host_isolation::isolated_command(env!("CARGO_BIN_EXE_terraphim-agent"));
        c.env("HOME", self._home.path())
            .env("XDG_DATA_HOME", self._home.path().join("data"))
            .args(["--robot", "linked-task", "--workspace"])
            .arg(&self.root);
        c
    }
    fn request(&self, value: Value) -> Output {
        let mut child = self
            .command()
            .arg("request")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(value.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    fn draft(&self, id: &str) -> Value {
        json!({"id":id,"destination":"tasks.md","title":"Follow up","quotation":"Line one\n- [ ] <fake>","context":"#work","sourceUrl":"https://example.org/thread#comment-7","sourceKind":"message"})
    }
}
fn ok(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn two_concurrent_clients_make_one_claim_then_resume_the_same_issue_after_a_write_failure() {
    let f = Fixture::new();
    let id = Ulid::new().to_string();
    let mut draft = f.draft(&id);
    draft["repository"] = json!("company/project");
    draft["connection"] = json!("company-gitea");
    let save = json!({"op":"save","draft":draft});
    let results = thread::scope(|s| {
        let left = s.spawn(|| ok(f.request(save.clone())));
        let right = s.spawn(|| ok(f.request(save.clone())));
        [left.join().unwrap(), right.join().unwrap()]
    });
    let claim = results
        .iter()
        .find(|r| r["status"] == "createTracker")
        .unwrap();
    assert_eq!(
        results
            .iter()
            .filter(|r| r["status"] == "trackerPending")
            .count(),
        1
    );
    let issue = "https://example.org/company/project/issues/8";
    assert!(
        !f.request(json!({"op":"attach","id":id,"token":"wrong","url":issue}))
            .status
            .success()
    );
    ok(f.request(json!({"op":"attach","id":id,"token":claim["token"],"url":issue})));
    let original = f.root.join("tasks.md");
    let renamed = f.root.join("moved.md");
    fs::rename(&original, &renamed).unwrap();
    assert!(!f.request(save.clone()).status.success());
    let show = ok(f.command().args(["show", &id]).output().unwrap());
    assert_eq!(show["status"], "pending");
    assert_eq!(show["trackerUrl"], issue);
    fs::rename(&renamed, &original).unwrap();
    for _ in 0..2 {
        assert_eq!(ok(f.request(save.clone()))["status"], "saved");
    }
    let contents = fs::read_to_string(&original).unwrap();
    assert_eq!(contents.matches("<!-- terraphim:block-id:").count(), 1);
    assert_eq!(contents.matches(issue).count(), 1);
    assert!(contents.contains("#work [Tracker]") && contents.contains("\r\n> [Source message]"));
    assert!(contents.contains("> - \\[ \\] \\<fake\\>"));
    let mut changed = draft;
    changed["title"] = json!("Edited after saving");
    assert!(
        !f.request(json!({"op":"save","draft":changed}))
            .status
            .success()
    );
    let list = ok(f.command().arg("list").output().unwrap());
    assert_eq!(list[0]["quotation"], "Line one\n- [ ] <fake>");
    assert_eq!(list[0]["trackerUrl"], issue);
}

#[test]
fn deliberate_captures_are_distinct_and_source_and_destination_are_confined() {
    let f = Fixture::new();
    let capture = || {
        ok(f.command()
            .args([
                "capture",
                "--destination",
                "tasks.md",
                "--title",
                "Follow up",
                "--quotation",
                "From a real note",
                "--source-url",
                "https://example.org/thread",
                "--context",
                "work",
            ])
            .output()
            .unwrap())
    };
    let first = capture();
    let second = capture();
    assert_ne!(first["id"], second["id"]);
    assert_eq!(
        fs::read_to_string(f.root.join("tasks.md"))
            .unwrap()
            .matches("<!-- terraphim:block-id:")
            .count(),
        2
    );
    let outside = f._home.path().join("outside.md");
    fs::write(&outside, "private").unwrap();
    for path in [Path::new("../outside.md"), outside.as_path()] {
        let mut d = f.draft(&Ulid::new().to_string());
        d["destination"] = json!(path);
        assert!(!f.request(json!({"op":"save","draft":d})).status.success());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, f.root.join("link.md")).unwrap();
        let mut d = f.draft(&Ulid::new().to_string());
        d["destination"] = json!("link.md");
        assert!(!f.request(json!({"op":"save","draft":d})).status.success());
    }
    assert_eq!(fs::read_to_string(outside).unwrap(), "private");
    let mut d = f.draft(&Ulid::new().to_string());
    d["sourceUrl"] = json!("file:///etc/passwd");
    assert!(!f.request(json!({"op":"save","draft":d})).status.success());
}

#[test]
fn uncertain_and_definite_failures_have_separate_recovery_paths() {
    let f = Fixture::new();
    let id = Ulid::new().to_string();
    let mut draft = f.draft(&id);
    draft["repository"] = json!("team/project");
    draft["connection"] = json!("gitea");
    let save = json!({"op":"save","draft":draft});
    let one = ok(f.request(save.clone()));
    ok(f.request(json!({"op":"release","id":id,"token":one["token"]})));
    let two = ok(f.request(save.clone()));
    assert_ne!(two["token"], one["token"]);
    let url = "https://example.org/team/project/issues/3";
    ok(f.request(json!({"op":"recover","draft":draft,"url":url})));
    assert_eq!(ok(f.request(save.clone()))["trackerUrl"], url);
    assert_eq!(ok(f.request(save))["status"], "saved");
}

#[test]
fn an_interrupted_utf8_append_resumes_without_writing_a_second_checkbox() {
    let f = Fixture::new();
    let id = Ulid::new().to_string();
    let mut draft = f.draft(&id);
    draft["quotation"] = json!("Résumé from the source.");
    let save = json!({"op":"save","draft":draft});
    ok(f.request(save.clone()));
    let note = f.root.join("tasks.md");
    let complete = fs::read(&note).unwrap();
    let interrupted = complete.iter().position(|&byte| byte == 0xC3).unwrap() + 1;
    fs::write(&note, &complete[..interrupted]).unwrap();
    // Rebuild the actual crash boundary: a durable plan and an interrupted note
    // write, before the final SQLite transaction could mark the receipt saved.
    let db = ["Library/Application Support", "data"]
        .iter()
        .map(|data| {
            f._home
                .path()
                .join(data)
                .join("terraphim/linked-tasks/receipts.sqlite3")
        })
        .find(|path| path.is_file())
        .unwrap();
    rusqlite::Connection::open(db)
        .unwrap()
        .execute("UPDATE captures SET saved=0 WHERE id=?1", [&id])
        .unwrap();
    assert_eq!(ok(f.request(save))["status"], "saved");
    assert_eq!(fs::read(note).unwrap(), complete);
}

#[test]
fn upgrades_pre_plan_databases_once_without_losing_completed_or_pending_receipts() {
    let f = Fixture::new();
    let local = if cfg!(target_os = "macos") {
        "Library/Application Support"
    } else {
        "data"
    };
    let parent = f._home.path().join(local).join("terraphim/linked-tasks");
    fs::create_dir_all(&parent).unwrap();
    let db = rusqlite::Connection::open(parent.join("receipts.sqlite3")).unwrap();
    db.execute_batch("CREATE TABLE captures (workspace TEXT NOT NULL, id TEXT NOT NULL, draft TEXT NOT NULL, tracker TEXT, claim TEXT, saved INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(workspace,id))").unwrap();
    let done = Ulid::new().to_string();
    let pending = Ulid::new().to_string();
    let already_created = "https://example.org/company/project/issues/4";
    for (id, saved) in [(&done, true), (&pending, false)] {
        let mut draft = f.draft(id);
        draft["context"] = json!("work");
        draft["repository"] = json!("company/project");
        draft["connection"] = json!("previous");
        db.execute(
            "INSERT INTO captures(workspace,id,draft,tracker,saved) VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                f.root.to_str().unwrap(),
                id,
                draft.to_string(),
                already_created,
                saved
            ],
        )
        .unwrap();
    }
    let inflight = Ulid::new().to_string();
    let mut waiting = f.draft(&inflight);
    waiting["repository"] = json!("company/project");
    waiting["connection"] = json!("previous");
    waiting["context"] = json!("work");
    db.execute(
        "INSERT INTO captures(workspace,id,draft,claim) VALUES(?1,?2,?3,?4)",
        rusqlite::params![
            f.root.to_str().unwrap(),
            inflight,
            waiting.to_string(),
            "existing-claim"
        ],
    )
    .unwrap();
    drop(db);
    assert_eq!(
        ok(f.request(json!({"op":"save","draft":waiting})))["status"],
        "trackerPending"
    );
    let new_draft = f.draft(&Ulid::new().to_string());
    for _ in 0..2 {
        assert_eq!(
            ok(f.request(json!({"op":"save","draft":new_draft})))["status"],
            "saved"
        );
        let old = ok(f.command().args(["show", &done]).output().unwrap());
        assert_eq!(old["status"], "saved");
        assert_eq!(old["trackerUrl"], already_created);
    }
    let mut retry = f.draft(&pending);
    retry["repository"] = json!("company/project");
    retry["connection"] = json!("previous");
    let receipt = ok(f.request(json!({"op":"save","draft":retry})));
    assert_eq!(receipt["status"], "saved");
    assert_eq!(receipt["trackerUrl"], already_created);
    assert_eq!(
        fs::read_to_string(f.root.join("tasks.md"))
            .unwrap()
            .matches(already_created)
            .count(),
        1
    );

    // An older composite key may allow an existing ID in a nested workspace.
    // Do not let a retry there claim a second tracker or alter the original.
    let nested = f.root.join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("tasks.md"), "# Other workspace").unwrap();
    let other = Fixture {
        _home: tempfile::tempdir().unwrap(),
        root: nested.clone(),
    };
    let mut command = other.command();
    command
        .env("HOME", f._home.path())
        .env("XDG_DATA_HOME", f._home.path().join("data"));
    let replay = command
        .args([
            "capture",
            "--destination",
            "tasks.md",
            "--id",
            &pending,
            "--title",
            "Another workspace",
            "--quotation",
            "Source",
            "--source-url",
            "https://example.org/thread",
        ])
        .output()
        .unwrap();
    assert!(!replay.status.success());
    assert_eq!(
        fs::read_to_string(nested.join("tasks.md")).unwrap(),
        "# Other workspace"
    );
}
