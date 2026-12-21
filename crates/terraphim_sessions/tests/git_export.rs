use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use terraphim_sessions::Session;
use terraphim_sessions::connector::{ImportOptions, NativeClaudeConnector, SessionConnector};
use terraphim_sessions::git_export::{
    Repository, checkpoint_turn, entire_checkpoints, export_atif, export_session, export_sessions,
    push_session, read_entire_checkpoint, session_ref,
};
use terraphim_sessions::producer::records_from_session;
use terraphim_sessions::record::SessionRecord;
use terraphim_sessions::record_log::FileRecordLog;

const SESSION: &str = "tests/fixtures/sessions/claude-code-write-edit.jsonl";
const ENTIRE: &str = "tests/fixtures/entire-checkpoint";
const CHECKPOINT: &str = "01M8SF5PXTED0TY8ZM4MGRR258";
const SYNTHETIC_TOKEN: &str = "sk-1234567890abcdef1234567890abcdef1234";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn repo() -> (TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "Session Tests"]);
    git(
        dir.path(),
        &["config", "user.email", "session-tests@localhost"],
    );
    git(dir.path(), &["commit", "-qm", "Initial", "--allow-empty"]);
    let repository = Repository::open(dir.path()).unwrap();
    (dir, repository)
}

async fn recorded(dir: &Path) -> (Session, FileRecordLog) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SESSION);
    let mut sessions = NativeClaudeConnector
        .import(&ImportOptions::new().with_path(fixture))
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1);
    let mut session = sessions.remove(0);
    session.title = Some(format!("Recorded session {SYNTHETIC_TOKEN}"));
    session.metadata.extra = serde_json::json!({(SYNTHETIC_TOKEN): SYNTHETIC_TOKEN});
    let log = FileRecordLog::create(dir, &session.id).unwrap();
    let mut log = log;
    for record in records_from_session(&session) {
        log.append(record).unwrap();
    }
    (session, log)
}

#[tokio::test]
async fn export_writes_session_and_turn_refs() {
    let (dir, repo) = repo();
    git(dir.path(), &["config", "terraphim.sessions.push", "true"]);
    let records = tempfile::tempdir().unwrap();
    let (session, log) = recorded(records.path()).await;
    let tree = export_session(&repo, &session, &log).unwrap();
    let reference = session_ref(&session.id).unwrap();
    assert_eq!(git(dir.path(), &["rev-parse", &reference]).trim(), tree);
    assert_eq!(
        git(dir.path(), &["ls-tree", "--name-only", &tree]),
        "metadata.json\nrecords.jsonl\n"
    );
    let jsonl = git(dir.path(), &["show", &format!("{tree}:records.jsonl")]);
    let imported: Vec<SessionRecord> = jsonl
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(imported, log.records().unwrap());
    let metadata = git(dir.path(), &["show", &format!("{tree}:metadata.json")]);
    assert!(!metadata.contains(SYNTHETIC_TOKEN));
    assert!(metadata.contains("Recorded session"));

    std::fs::write(dir.path().join("private.txt"), SYNTHETIC_TOKEN).unwrap();
    let checkpoint = checkpoint_turn(&repo, &session.id, 1).unwrap();
    assert_eq!(
        git(dir.path(), &["show", &format!("{checkpoint}:private.txt")]),
        SYNTHETIC_TOKEN
    );
    assert_eq!(repo.provenance_refs().unwrap().len(), 2);

    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "--bare", "-q"]);
    git(
        dir.path(),
        &["remote", "add", "local", remote.path().to_str().unwrap()],
    );
    git(dir.path(), &["config", "remote.local.mirror", "true"]);
    git(
        dir.path(),
        &[
            "config",
            "remote.local.push",
            "refs/terraphim/*:refs/terraphim/*",
        ],
    );
    git(dir.path(), &["config", "push.followTags", "true"]);
    assert!(push_session(&repo, &session, &log, "--all").is_err());
    assert!(git(remote.path(), &["for-each-ref"]).is_empty());
    push_session(&repo, &session, &log, "local").unwrap();
    assert_eq!(
        git(remote.path(), &["for-each-ref", "--format=%(refname)"]).trim(),
        reference
    );
    assert!(
        !Command::new("git")
            .current_dir(remote.path())
            .args(["cat-file", "-e", &checkpoint])
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn publishing_an_appended_log_advances_only_redacted_commit_history() {
    let (dir, repo) = repo();
    git(dir.path(), &["config", "terraphim.sessions.push", "true"]);
    let logs = tempfile::tempdir().unwrap();
    let (session, full) = recorded(logs.path()).await;
    let partial_dir = tempfile::tempdir().unwrap();
    let mut partial = FileRecordLog::create(partial_dir.path(), &session.id).unwrap();
    let first_record = full.records().unwrap().into_iter().next().unwrap();
    partial.append(first_record).unwrap();
    let reference = session_ref(&session.id).unwrap();
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "--bare", "-q"]);
    git(
        dir.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );

    push_session(&repo, &session, &partial, "origin").unwrap();
    let initial = git(remote.path(), &["rev-parse", &reference])
        .trim()
        .to_owned();
    assert_eq!(
        git(remote.path(), &["cat-file", "-t", &initial]).trim(),
        "commit"
    );
    push_session(&repo, &session, &partial, "origin").unwrap();
    assert_eq!(
        git(remote.path(), &["rev-parse", &reference]).trim(),
        initial
    );
    push_session(&repo, &session, &full, "origin").unwrap();
    let latest = git(remote.path(), &["rev-parse", &reference])
        .trim()
        .to_owned();
    assert_ne!(latest, initial);
    assert_eq!(
        git(remote.path(), &["rev-parse", &format!("{latest}^")]).trim(),
        initial
    );
    assert_eq!(
        git(remote.path(), &["rev-list", "--count", &reference]).trim(),
        "2"
    );
    assert!(push_session(&repo, &session, &partial, "origin").is_err());
    assert_eq!(
        git(remote.path(), &["rev-parse", &reference]).trim(),
        latest
    );

    let checkpoint = checkpoint_turn(&repo, &session.id, 2).unwrap();
    git(dir.path(), &["update-ref", &reference, &checkpoint]);
    assert!(push_session(&repo, &session, &full, "origin").is_err());
    assert_eq!(
        git(remote.path(), &["rev-parse", &reference]).trim(),
        latest
    );
    assert!(
        !Command::new("git")
            .current_dir(remote.path())
            .args(["cat-file", "-e", &checkpoint])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[tokio::test]
async fn export_disabled_by_default() {
    let (dir, repo) = repo();
    let records = tempfile::tempdir().unwrap();
    let (session, log) = recorded(records.path()).await;
    assert!(!repo.export_enabled().unwrap());
    assert!(export_session(&repo, &session, &log).is_err());
    assert!(checkpoint_turn(&repo, &session.id, 1).is_err());
    assert!(repo.provenance_refs().unwrap().is_empty());
    git(dir.path(), &["config", "terraphim.sessions.push", "true"]);
    assert!(export_session(&repo, &session, &log).is_ok());
}

#[test]
fn read_entire_checkpoint_fixture() {
    let (dir, repo) = repo();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(ENTIRE);
    std::fs::create_dir(dir.path().join("0")).unwrap();
    for path in ["metadata.json", "0/metadata.json", "0/transcript.jsonl"] {
        std::fs::copy(fixture.join(path), dir.path().join(path)).unwrap();
    }
    git(dir.path(), &["add", "--", "."]);
    let tree = git(dir.path(), &["write-tree"]);
    let object = git(
        dir.path(),
        &["commit-tree", tree.trim(), "-m", "Entire fixture"],
    );
    let reference = format!("refs/entire/checkpoints/58/{CHECKPOINT}");
    git(dir.path(), &["update-ref", &reference, object.trim()]);
    git(
        dir.path(),
        &[
            "commit",
            "--allow-empty",
            "-qm",
            &format!("Squashed commit\n\nEntire-Checkpoint: {CHECKPOINT}\n\nFurther details"),
        ],
    );
    let refs = git(dir.path(), &["show-ref"]);
    let index = std::fs::read(repo.git_path("index").unwrap()).unwrap();
    let views = entire_checkpoints(&repo, "HEAD").unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].metadata["files_touched"][0], "hello.py");
    assert_eq!(views[0].sessions[0].metadata["agent"], "Claude Code");
    let call = &views[0].sessions[0].transcript[0]["content"][0];
    assert_eq!(call["id"], "toolu_017r3gRDF6ajAZ9f2LYea4Lg");
    assert_eq!(call["input"]["file_path"], "hello.py");
    assert_eq!(call["result"]["status"], "success");
    assert!(read_entire_checkpoint(&repo, "01M8SF5PXTED0TY8ZM4MGRR259").is_err());
    assert!(entire_checkpoints(&repo, "HEAD^").unwrap().is_empty());
    assert_eq!(git(dir.path(), &["show-ref"]), refs);
    assert_eq!(
        std::fs::read(repo.git_path("index").unwrap()).unwrap(),
        index
    );
}

#[tokio::test]
async fn export_atif_uses_harbor_trajectory_fields() {
    let records = tempfile::tempdir().unwrap();
    let (session, log) = recorded(records.path()).await;
    let trajectory = export_atif(&session, &log).unwrap();
    let steps = trajectory["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[0]["source"], "user");
    let ids: Vec<_> = steps
        .iter()
        .flat_map(|step| {
            step["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|call| {
                    assert_eq!(
                        step["observation"]["results"][0]["source_call_id"],
                        call["tool_call_id"]
                    );
                    call["tool_call_id"].as_str().unwrap()
                })
        })
        .collect();
    assert_eq!(
        ids,
        [
            "toolu_01RUbEaWZH8Sr8V8SnNh7nw1",
            "toolu_0167y1Jt8uCEVAPvD5zx4iNV"
        ]
    );
    assert!(steps.iter().all(|step| step["message"].is_string()));
    assert!(
        !serde_json::to_string(&trajectory)
            .unwrap()
            .contains(SYNTHETIC_TOKEN)
    );
    assert_eq!(steps[3]["tool_calls"], Value::Null);
}

#[tokio::test]
async fn invalid_record_log_leaves_the_ref_transaction_unpublished() {
    let (dir, repo) = repo();
    git(dir.path(), &["config", "terraphim.sessions.push", "true"]);
    let good = tempfile::tempdir().unwrap();
    let bad = tempfile::tempdir().unwrap();
    let (session, log) = recorded(good.path()).await;
    let (_, bad_log) = recorded(bad.path()).await;
    std::fs::write(bad_log.path(), "{}\n").unwrap();
    assert!(export_sessions(&repo, [(&session, &log), (&session, &bad_log)]).is_err());
    assert!(repo.provenance_refs().unwrap().is_empty());
    assert!(export_session(&repo, &session, &log).is_ok());
}

#[tokio::test]
async fn export_atif_preserves_redacted_reasoning() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SESSION);
    let source = std::fs::read_to_string(fixture).unwrap();
    let transcript = directory.path().join("reasoning.jsonl");
    let mut entries: Vec<Value> = source
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    entries[1]["message"]["content"].as_array_mut().unwrap().insert(0, serde_json::json!({
        "type": "thinking",
        "thinking": format!("Compare this token {SYNTHETIC_TOKEN} with the expected output"),
    }));
    std::fs::write(
        &transcript,
        entries
            .into_iter()
            .map(|entry| entry.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let session = NativeClaudeConnector
        .import(&ImportOptions::new().with_path(transcript))
        .await
        .unwrap()
        .remove(0);
    let session = terraphim_sessions::connector::import_trajectory(&session)
        .await
        .unwrap();
    let mut log = FileRecordLog::create(directory.path(), &session.id).unwrap();
    for record in terraphim_sessions::producer::trajectory_records_from_session(&session) {
        log.append(record).unwrap();
    }
    let trajectory = export_atif(&session, &log).unwrap();
    let reasoning = trajectory["steps"][1]["reasoning_content"]
        .as_str()
        .unwrap();
    assert_eq!(
        reasoning,
        "Compare this token [OPENAI_KEY_REDACTED] with the expected output"
    );
    assert!(
        !std::fs::read_to_string(log.path())
            .unwrap()
            .contains(SYNTHETIC_TOKEN)
    );
}

#[tokio::test]
async fn reopening_a_pre_export_ledger_keeps_its_hashes_and_appends_the_next_result() {
    use terraphim_sessions::record::AppendOutcome;
    use terraphim_sessions::record_log::log_path;

    let directory = tempfile::tempdir().unwrap();
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SESSION)).unwrap();
    let mut entries: Vec<Value> = source
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    entries[1]["message"]["content"]
        .as_array_mut()
        .unwrap()
        .insert(
            0,
            serde_json::json!({
                "type": "thinking", "thinking": "Inspect the recorded edit."
            }),
        );
    let transcript = directory.path().join("upgrade.jsonl");
    std::fs::write(
        &transcript,
        entries
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let session = NativeClaudeConnector
        .import(&ImportOptions::new().with_path(transcript))
        .await
        .unwrap()
        .remove(0);
    let rows = records_from_session(&session);

    // Produced by the preceding revision's connector, producer and FileRecordLog
    // from the first four entries above, before the second tool result arrived.
    let old_bytes = include_bytes!("fixtures/sessions/pre-export-claude-prefix.jsonl");
    let path = log_path(directory.path(), &session.id).unwrap();
    std::fs::write(&path, old_bytes).unwrap();
    let mut log = FileRecordLog::open(directory.path(), &session.id).unwrap();
    let old_count = log.records().unwrap().len();
    assert!(old_count > 1 && rows.len() > old_count);
    for row in &rows[..old_count] {
        assert_eq!(log.append(row.clone()).unwrap(), AppendOutcome::Duplicate);
    }
    assert_eq!(std::fs::read(&path).unwrap(), old_bytes);
    for row in &rows[old_count..] {
        assert_eq!(log.append(row.clone()).unwrap(), AppendOutcome::Recorded);
    }
    assert!(std::fs::read(&path).unwrap().starts_with(old_bytes));
    assert_eq!(
        FileRecordLog::open(directory.path(), &session.id)
            .unwrap()
            .records()
            .unwrap(),
        rows
    );
}

#[cfg(feature = "codex-connector")]
#[tokio::test]
async fn codex_summary_leaves_canonical_sequences_and_turns_unchanged() {
    use terraphim_sessions::connector::{CodexConnector, import_trajectory};
    use terraphim_sessions::producer::trajectory_records_from_session;
    let directory = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sessions/codex-apply-patch.jsonl");
    let recorded = CodexConnector
        .import(&ImportOptions::new().with_path(source.clone()))
        .await
        .unwrap()
        .remove(0);
    let lines = std::fs::read_to_string(source).unwrap();
    let mut lines: Vec<_> = lines.lines().map(str::to_owned).collect();
    let timestamp = serde_json::from_str::<Value>(&lines[2]).unwrap()["timestamp"].clone();
    lines.insert(2, serde_json::json!({"timestamp":timestamp,"type":"response_item","payload":{
        "type":"reasoning","summary":[{"type":"summary_text","text":"Inspect the recorded edit."}]
    }}).to_string());
    let input = directory.path().join("codex.jsonl");
    std::fs::write(&input, lines.join("\n")).unwrap();
    let session = CodexConnector
        .import(&ImportOptions::new().with_path(input))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        records_from_session(&session),
        records_from_session(&recorded)
    );
    let trajectory = import_trajectory(&session).await.unwrap();
    let projected = trajectory_records_from_session(&trajectory);
    assert_eq!(projected.len(), records_from_session(&recorded).len() + 1);
    assert!(projected.iter().any(|row| matches!(&row.body, terraphim_sessions::record::RecordBody::Update(item) if item["sessionUpdate"]=="agent_thought_chunk" && item["content"]["text"]=="Inspect the recorded edit.")));
}
