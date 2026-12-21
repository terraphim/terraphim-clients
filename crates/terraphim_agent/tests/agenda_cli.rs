#[path = "support/host_isolation.rs"]
mod host_isolation;

use serde_json::Value;
use std::process::Output;
use tempfile::TempDir;

fn invoke(dir: &TempDir, args: &[&str]) -> Output {
    host_isolation::isolated_command(env!("CARGO_BIN_EXE_terraphim-agent"))
        .env(
            "TERRAPHIM_AGENDA_DB",
            dir.path().join("planner/agenda.sqlite3"),
        )
        .args(["--robot", "agenda"])
        .args(args)
        .output()
        .unwrap()
}

fn ok(dir: &TempDir, args: &[&str]) -> Value {
    let out = invoke(dir, args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
}

const TASK: &str = "https://github.com/terraphim/terraphim-ai/issues/42";
fn reserve<'a>(id: &'a str, start: &'a str) -> Vec<&'a str> {
    vec![
        "reserve",
        "--id",
        id,
        "--task",
        TASK,
        "--title",
        "Read the notes",
        "--start",
        start,
        "--zone",
        "Europe/London",
        "--minutes",
        "60",
    ]
}

#[test]
fn adjacent_slots_overlap_confirmation_retries_and_concurrent_edits() {
    let dir = TempDir::new().unwrap();
    let first = reserve("first", "2026-10-10T09:00");
    assert_eq!(ok(&dir, &first)["state"], "saved");
    assert_eq!(ok(&dir, &first)["slots"][0]["revision"], 1);
    assert_eq!(
        ok(&dir, &reserve("adjacent", "2026-10-10T10:00"))["state"],
        "saved"
    );
    let mut overlap = reserve("overlap", "2026-10-10T09:30");
    assert!(!invoke(&dir, &overlap).status.success());
    overlap.push("--check");
    let preview = ok(&dir, &overlap);
    assert_eq!(preview["slots"].as_array().unwrap().len(), 2);
    overlap.pop();
    overlap.extend([
        "--accept-overlap",
        preview["confirmation"].as_str().unwrap(),
    ]);
    ok(&dir, &["cancel", "adjacent", "--revision", "1"]);
    assert!(
        !invoke(&dir, &overlap).status.success(),
        "stale overlap confirmation"
    );
    overlap.truncate(overlap.len() - 2);
    overlap.push("--check");
    let revised = ok(&dir, &overlap);
    assert_eq!(revised["slots"].as_array().unwrap().len(), 1);
    overlap.pop();
    overlap.extend([
        "--accept-overlap",
        revised["confirmation"].as_str().unwrap(),
    ]);
    ok(&dir, &overlap);
    let movement = [
        "move",
        "first",
        "--revision",
        "1",
        "--start",
        "2026-10-11T12:00",
        "--zone",
        "Europe/London",
    ];
    std::thread::scope(|s| {
        let a = s.spawn(|| invoke(&dir, &movement).status.success());
        let b = s.spawn(|| invoke(&dir, &movement).status.success());
        assert_ne!(a.join().unwrap(), b.join().unwrap());
    });
    assert!(
        !invoke(&dir, &["cancel", "first", "--revision", "1"])
            .status
            .success()
    );
    ok(&dir, &["cancel", "first", "--revision", "2"]);
    assert!(
        !invoke(&dir, &first).status.success(),
        "cancelled id cannot be replayed"
    );
    let week = ok(
        &dir,
        &[
            "list",
            "--day",
            "2026-10-10",
            "--days",
            "7",
            "--zone",
            "UTC",
        ],
    );
    assert_eq!(week["slots"].as_array().unwrap().len(), 1);
    assert_eq!(week["slots"][0]["task"], TASK);
    assert_eq!(
        ok(&dir, &["task", "--task", TASK])["slots"][0]["id"],
        "overlap"
    );
    assert!(
        ok(&dir, &["task", "--task", "different"])["slots"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn spring_gap_fall_fold_and_day_boundaries_use_civil_zone() {
    let dir = TempDir::new().unwrap();
    assert!(
        !invoke(&dir, &reserve("gap", "2026-03-29T01:30"))
            .status
            .success()
    );
    assert!(
        !invoke(&dir, &reserve("fold", "2026-10-25T01:30"))
            .status
            .success()
    );
    assert!(
        !invoke(&dir, &reserve("wrong", "2026-10-25T01:30:00+02:00"))
            .status
            .success()
    );
    ok(&dir, &reserve("early", "2026-10-25T01:30:00+01:00"));
    ok(&dir, &reserve("late", "2026-10-25T01:30:00+00:00"));
    let day = ok(
        &dir,
        &["list", "--day", "2026-10-25", "--zone", "America/New_York"],
    );
    assert_eq!(day["slots"].as_array().unwrap().len(), 0);
    let day = ok(
        &dir,
        &["list", "--day", "2026-10-24", "--zone", "America/New_York"],
    );
    assert_eq!(day["slots"][1]["local_start"], "2026-10-25T01:30:00+00:00");
    assert_eq!(day["slots"][1]["start"], "2026-10-24T21:30:00-04:00");
    ok(&dir, &reserve("midnight", "2026-03-29T23:30"));
    let day = ok(
        &dir,
        &["list", "--day", "2026-03-30", "--zone", "Europe/London"],
    );
    assert_eq!(day["slots"][0]["id"], "midnight");
}
