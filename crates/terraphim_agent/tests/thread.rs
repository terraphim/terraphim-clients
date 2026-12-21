#![cfg(all(feature = "repl-sessions", unix))]

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const SESSION_ID: &str = "4308dea4-024a-4e5a-874b-1e95a8761906";
const SESSION: &str = "claude-code-native:4308dea4-024a-4e5a-874b-1e95a8761906";
const FIXTURE: &str =
    include_str!("../../terraphim_sessions/tests/fixtures/sessions/claude-code-write-edit.jsonl");
const CODEX_FIXTURE: &str =
    include_str!("../../terraphim_sessions/tests/fixtures/sessions/codex-apply-patch.jsonl");

struct TestRepo {
    temp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl TestRepo {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let home = temp.path().join("home");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&home).unwrap();
        let repo = Self { temp, root, home };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "user.name", "Thread Tests"]);
        repo.git(&["config", "user.email", "thread-tests@localhost"]);
        fs::write(repo.root.join("hello.py"), "original\n").unwrap();
        fs::write(repo.root.join(".gitignore"), "ignored.txt\n").unwrap();
        repo.git(&["add", "--", "."]);
        repo.git(&["commit", "-qm", "Initial"]);
        repo
    }

    fn command(&self, program: &str, cwd: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(cwd)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("TERRAPHIM_SKIP_UPDATE_CHECK", "1");
        command
    }

    fn git(&self, args: &[&str]) -> String {
        checked(self.command("git", &self.root).args(args).output().unwrap())
    }

    fn agent(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_terraphim-agent"), &self.root)
            .args(args)
            .output()
            .unwrap()
    }

    fn enable(&self) {
        self.git(&["config", "terraphim.sessions.push", "true"]);
    }

    fn transcript(&self, id: &str, cwd: &Path, filename: &str, time: Timestamp) -> PathBuf {
        let directory = self.home.join(".claude/projects/recorded");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(format!("{id}.jsonl"));
        let mut output = String::new();
        for line in FIXTURE.lines() {
            let line = line
                .replace("/work/cc-repo", cwd.to_str().unwrap())
                .replace("hello.py", filename);
            let mut entry: Value = serde_json::from_str(&line).unwrap();
            entry["sessionId"] = json!(id);
            entry["timestamp"] = json!(time);
            output.push_str(&entry.to_string());
            output.push('\n');
        }
        fs::write(&path, output).unwrap();
        path
    }

    fn recent(&self) -> PathBuf {
        self.transcript(
            SESSION_ID,
            &self.root,
            "hello.py",
            Timestamp::now() - SignedDuration::from_secs(5),
        )
    }

    fn index(&self) -> Vec<u8> {
        fs::read(self.root.join(".git/index")).unwrap()
    }
}

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn hook_writes_trailers_for_overlapping_sessions() {
    let repo = TestRepo::new();
    let recent = Timestamp::now() - SignedDuration::from_secs(5);
    repo.recent();
    repo.transcript("elsewhere", &repo.root, "other.py", recent);
    repo.transcript(
        "old",
        &repo.root,
        "hello.py",
        recent - SignedDuration::from_hours(5),
    );

    let linked = repo.temp.path().join("linked");
    repo.git(&[
        "worktree",
        "add",
        "--detach",
        linked.to_str().unwrap(),
        "HEAD",
    ]);
    repo.transcript("other-worktree", &linked, "hello.py", recent);

    // Existing hook at a configured hooksPath sees all original arguments and
    // edits the message before our hook. Its sibling also continues running.
    repo.git(&["config", "core.hooksPath", ".git/custom-hooks"]);
    let hooks = repo.root.join(".git/custom-hooks");
    fs::create_dir(&hooks).unwrap();
    let old_hook = b"#!/bin/sh\nprintf '\\nPrevious hook (%s)\\n' \"$2\" >> \"$1\"\n";
    fs::write(hooks.join("prepare-commit-msg"), old_hook).unwrap();
    fs::set_permissions(
        hooks.join("prepare-commit-msg"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fs::write(
        hooks.join("post-commit"),
        b"#!/bin/sh\nprintf post > .git/thread-post-commit\n",
    )
    .unwrap();
    fs::set_permissions(hooks.join("post-commit"), fs::Permissions::from_mode(0o755)).unwrap();

    checked(repo.agent(&["thread", "hooks", "install"]));
    checked(repo.agent(&["thread", "hooks", "install"]));
    assert_eq!(
        fs::read(hooks.join("prepare-commit-msg.terraphim-original")).unwrap(),
        old_hook
    );
    repo.enable();
    fs::write(repo.root.join("hello.py"), "updated\n").unwrap();
    fs::write(repo.root.join("outside.txt"), "unstaged\n").unwrap();
    fs::write(repo.root.join("other.py"), "staged separately\n").unwrap();
    repo.git(&["add", "--", "other.py"]);
    // Git's partial commit uses its own temporary index and leaves other.py staged.
    repo.git(&["commit", "-qm", "Recorded write", "--", "hello.py"]);
    let message = repo.git(&["show", "-s", "--format=%B"]);
    assert!(message.contains("Previous hook (message)"));
    assert_eq!(
        message
            .lines()
            .filter(|line| line.starts_with("Terraphim-Session:"))
            .collect::<Vec<_>>(),
        [format!("Terraphim-Session: {SESSION}")]
    );
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "other.py\n");
    assert!(repo.root.join(".git/thread-post-commit").exists());
    let refs = repo.git(&["for-each-ref", "--format=%(refname)", "refs/terraphim"]);
    assert_eq!(refs.lines().count(), 1);

    let message_file = repo.temp.path().join("message");
    fs::write(
        &message_file,
        "Title\n\n# ------------------------ >8 ------------------------\nverbose diff\n",
    )
    .unwrap();
    fs::write(repo.root.join("hello.py"), "second update\n").unwrap();
    repo.git(&["add", "--", "hello.py"]);
    // Direct invocation checks the commit-message edit without changing Git's real index.
    let index = repo.index();
    for _ in 0..2 {
        checked(repo.agent(&["thread", "commit-msg", message_file.to_str().unwrap()]));
    }
    assert_eq!(repo.index(), index);
    let message = fs::read_to_string(&message_file).unwrap();
    assert_eq!(message.matches(SESSION).count(), 1);
    assert!(message.find(SESSION).unwrap() < message.find(">8").unwrap());
}

#[test]
fn fork_from_turn_checkpoint() {
    let repo = TestRepo::new();
    let path = repo.recent();
    fs::write(repo.root.join("hello.py"), "staged version\n").unwrap();
    repo.git(&["add", "--", "hello.py"]);
    fs::write(repo.root.join("hello.py"), "worktree version\n").unwrap();
    fs::write(repo.root.join("new.txt"), "untracked\n").unwrap();
    fs::write(repo.root.join("ignored.txt"), "ignored\n").unwrap();
    let index = repo.index();
    let args = [
        "thread",
        "checkpoint",
        SESSION,
        "--source",
        "claude-code",
        "--path",
        path.to_str().unwrap(),
        "--turn",
        "1",
    ];
    assert!(!repo.agent(&args).status.success());
    assert!(repo.git(&["for-each-ref", "refs/terraphim"]).is_empty());
    repo.enable();

    let payload = json!({
        "hook_event_name": "Stop",
        "cwd": repo.root,
        "session_id": SESSION_ID,
        "transcript_path": path,
    });
    let mut source_hook = repo
        .command(env!("CARGO_BIN_EXE_terraphim-agent"), &repo.root)
        .args(["thread", "hooks", "capture", "--source", "claude-code"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    source_hook
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    checked(source_hook.wait_with_output().unwrap());
    let original = checked(repo.agent(&args));
    fs::write(repo.root.join("hello.py"), "after checkpoint\n").unwrap();
    assert_eq!(checked(repo.agent(&args)), original);
    assert_eq!(repo.index(), index);

    // A later source turn gets its own checkpoint and leaves turn 1 intact.
    let mut transcript = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(
        transcript,
        "{}",
        json!({
            "type": "user",
            "sessionId": SESSION_ID,
            "cwd": repo.root,
            "timestamp": Timestamp::now(),
            "message": {"role": "user", "content": "Next turn"}
        })
    )
    .unwrap();
    let later = checked(repo.agent(&[
        "thread",
        "checkpoint",
        SESSION,
        "--source",
        "claude-code",
        "--path",
        path.to_str().unwrap(),
        "--turn",
        "9",
    ]));
    assert_ne!(later, original);

    let fork = repo.temp.path().join("turn-1");
    let fork_path = fork.to_str().unwrap();
    assert!(
        !repo
            .agent(&["thread", "fork", SESSION, "--turn", "99", fork_path])
            .status
            .success()
    );
    assert!(!fork.exists());
    checked(repo.agent(&["thread", "fork", SESSION, "--turn", "1", fork_path]));
    assert_eq!(
        fs::read_to_string(fork.join("hello.py")).unwrap(),
        "worktree version\n"
    );
    assert_eq!(
        fs::read_to_string(fork.join("new.txt")).unwrap(),
        "untracked\n"
    );
    assert!(!fork.join("ignored.txt").exists());
    assert_eq!(repo.index(), index);
    let status: Value = serde_json::from_str(&checked(
        repo.agent(&["--format", "json", "thread", "status"]),
    ))
    .unwrap();
    assert_eq!(status["export_enabled"], true);
    assert_eq!(status["refs"].as_array().unwrap().len(), 2);
}

#[test]
fn capture_codex_notification() {
    let repo = TestRepo::new();
    repo.enable();
    let directory = repo.home.join(".codex/sessions");
    fs::create_dir_all(&directory).unwrap();
    let mut lines: Vec<Value> = CODEX_FIXTURE
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let id = lines[0]["payload"]["id"].as_str().unwrap().to_owned();
    lines[0]["payload"]["cwd"] = json!(repo.root);
    let path = directory.join("rollout-recorded.jsonl");
    fs::write(
        &path,
        lines
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let payload = json!({"type":"agent-turn-complete","thread-id": id,"cwd": repo.root});
    checked(repo.agent(&[
        "thread",
        "hooks",
        "capture",
        "--source",
        "codex",
        &payload.to_string(),
    ]));
    let refs = repo.git(&["for-each-ref", "--format=%(refname)", "refs/terraphim"]);
    assert!(refs.starts_with("refs/terraphim/threads/codex%3A"));
    assert!(refs.ends_with("/turns/1\n"));
}

#[test]
fn hook_maps_session_subdirectory_writes_to_repository_paths() {
    let repo = TestRepo::new();
    repo.enable();
    let project = repo.root.join("subdir");
    fs::create_dir(&project).unwrap();
    repo.transcript(
        SESSION_ID,
        &project,
        "hello.py",
        Timestamp::now() - SignedDuration::from_secs(5),
    );
    fs::write(project.join("hello.py"), "new file\n").unwrap();
    repo.git(&["add", "--", "subdir/hello.py"]);
    checked(repo.agent(&["thread", "hooks", "install"]));
    repo.git(&["commit", "-qm", "Subdirectory write"]);
    assert!(repo.git(&["show", "-s", "--format=%B"]).contains(SESSION));
    let reference = repo.git(&[
        "for-each-ref",
        "--format=%(refname)",
        "refs/terraphim/sessions",
    ]);
    let logs = repo.git(&["show", &format!("{}:records.jsonl", reference.trim())]);
    let writes: Vec<_> = logs
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["body"]["payload"]["effect"] == "file_write")
        .collect();
    assert_eq!(writes.len(), 2);
    assert!(
        writes
            .iter()
            .all(|record| record["body"]["payload"]["path"] == "subdir/hello.py")
    );
}

#[test]
fn atif_cli_exports_the_recorded_session_without_creating_refs() {
    let repo = TestRepo::new();
    let transcript = repo.recent();
    let output = checked(repo.agent(&[
        "thread",
        "export",
        SESSION,
        "--source",
        "claude-code",
        "--path",
        transcript.to_str().unwrap(),
        "--format",
        "atif",
    ]));
    let trajectory: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(trajectory["schema_version"], "ATIF-v1.5");
    let steps = trajectory["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 4);
    assert_eq!(
        steps[1]["tool_calls"][0]["tool_call_id"],
        "toolu_01RUbEaWZH8Sr8V8SnNh7nw1"
    );
    assert_eq!(
        steps[2]["observation"]["results"][0]["source_call_id"],
        "toolu_0167y1Jt8uCEVAPvD5zx4iNV"
    );
    assert!(repo.git(&["for-each-ref", "refs/terraphim"]).is_empty());
}
