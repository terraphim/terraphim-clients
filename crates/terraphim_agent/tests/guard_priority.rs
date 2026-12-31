//! Regression tests for #129: `terraphim-agent guard --explain` reveals the
//! priority order (allowlist > destructive > suspicious > default) and the
//! docs match the runtime behaviour.
//!
//! Spawns the compiled binary directly via `CARGO_BIN_EXE_terraphim-agent`.

#[path = "support/host_isolation.rs"]
mod host_isolation;

use std::process::Stdio;

fn agent_binary() -> &'static str {
    env!("CARGO_BIN_EXE_terraphim-agent")
}

fn run_guard(args: &[&str], stdin_payload: Option<&str>) -> (i32, String, String) {
    run_guard_with_env(args, stdin_payload, &[])
}

fn run_guard_with_env(
    args: &[&str],
    stdin_payload: Option<&str>,
    env: &[(&str, &str)],
) -> (i32, String, String) {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let mut cmd = host_isolation::isolated_command(agent_binary());
    cmd.arg("guard").args(args).current_dir(tmp.path());
    cmd.envs(env.iter().copied());
    if stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("failed to spawn terraphim-agent guard");
    if let (Some(payload), Some(mut stdin)) = (stdin_payload, child.stdin.take()) {
        use std::io::Write;
        stdin
            .write_all(payload.as_bytes())
            .expect("failed to write to stdin");
    }

    let output = child.wait_with_output().expect("failed to read output");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    (output.status.code().unwrap_or(-1), stdout, stderr)
}

#[test]
fn skill_scan_reports_only_line_numbers_and_policy() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("SKILL.md");
    std::fs::write(&path, "Use `op inject`.\nRun `op read fake-value`.").unwrap();
    let (code, stdout, stderr) = run_guard(&["--skill", path.to_str().unwrap(), "--json"], None);
    assert_eq!(code, 1);
    assert!(!stdout.contains("fake-value") && !stderr.contains("fake-value"));
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["lines"], serde_json::json!([2]));
}

#[test]
fn the_op_rule_applies_only_when_the_host_turns_it_on() {
    let command = Some("op read op://fake/test/token");
    for env in [&[][..], &[("TERRAPHIM_GUARD_OP_INJECT_ONLY", "0")][..]] {
        let (code, stdout, stderr) = run_guard_with_env(&["--json"], command, env);
        assert_eq!(code, 0, "{env:?}: {stderr}");
        let result: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
        assert_eq!(result["decision"], "allow", "{env:?}");
    }

    let on = [("TERRAPHIM_GUARD_OP_INJECT_ONLY", "1")];
    // With `--json` the decision is in the output, and the exit code stays 0.
    let (code, stdout, stderr) = run_guard_with_env(&["--json"], command, &on);
    assert_eq!(code, 0, "{stderr}");
    let result: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(result["decision"], "block");
    assert!(!stdout.contains("fake/test") && !stderr.contains("fake/test"));

    let (code, stdout, stderr) = run_guard_with_env(&[], command, &on);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("BLOCKED"), "{stderr}");
    assert!(!stdout.contains("fake/test") && !stderr.contains("fake/test"));
}

#[test]
fn allowlist_short_circuits_before_destructive() {
    // `rm -rf /tmp/foo` matches both the allowlist (`rm -rf /tmp/`) and the
    // destructive pattern (`rm -rf`). The allowlist must win so the trace
    // shows exactly one stage with outcome=allow.
    let (code, stdout, _stderr) = run_guard(&["--explain", "--json"], Some("rm -rf /tmp/foo"));
    assert_eq!(code, 0);
    let trace: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("expected JSON trace");
    assert_eq!(trace["decision"], "allow");
    let stages = trace["stages"].as_array().expect("stages must be array");
    assert_eq!(stages.len(), 1, "allowlist must short-circuit");
    assert_eq!(stages[0]["stage"], "allowlist");
    assert_eq!(stages[0]["matched"], true);
    assert_eq!(stages[0]["outcome"], "allow");
}

#[test]
fn destructive_short_circuits_before_suspicious() {
    // `rm -rf /` is not in the allowlist; destructive must block before
    // suspicious ever runs.
    let (code, stdout, _stderr) =
        run_guard(&["--explain", "--json", "--fail-open"], Some("rm -rf /"));
    assert_eq!(code, 0);
    let trace: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("expected JSON trace");
    assert_eq!(trace["decision"], "block");
    let stages = trace["stages"].as_array().expect("stages must be array");
    // Two stages run: allowlist (no_match) + destructive (block).
    assert_eq!(stages.len(), 2, "destructive must short-circuit");
    assert_eq!(stages[0]["stage"], "allowlist");
    assert_eq!(stages[0]["matched"], false);
    assert_eq!(stages[1]["stage"], "destructive");
    assert_eq!(stages[1]["matched"], true);
    assert_eq!(stages[1]["outcome"], "block");
    assert_eq!(stages[1]["matched_term"], "rm -rf");
}

#[test]
fn default_allow_path_emits_default_stage() {
    // `echo hello` matches nothing -- the trace must include the
    // `default` stage with outcome=allow.
    let (code, stdout, _stderr) = run_guard(&["--explain", "--json"], Some("echo hello"));
    assert_eq!(code, 0);
    let trace: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("expected JSON trace");
    assert_eq!(trace["decision"], "allow");
    let stages = trace["stages"].as_array().expect("stages must be array");
    assert_eq!(stages.len(), 4, "all four stages must be reported");
    assert_eq!(stages[3]["stage"], "default");
    assert_eq!(stages[3]["outcome"], "allow");
}

#[test]
fn explain_exits_one_on_block() {
    // Without --fail-open, a blocked command must exit 1 even with --explain
    // so the trace can be used as a gate in shell pipelines.
    let (code, _stdout, stderr) = run_guard(&["--explain"], Some("rm -rf /"));
    assert_eq!(code, 1, "blocked command must exit 1");
    assert!(
        stderr.contains("stage=destructive"),
        "trace must be on stderr; got: {}",
        stderr
    );
}

#[test]
fn explain_text_output_is_human_readable() {
    let (code, _stdout, stderr) = run_guard(&["--explain"], Some("echo hello"));
    assert_eq!(code, 0);
    assert!(stderr.contains("# guard evaluation trace"));
    assert!(stderr.contains("# stage=allowlist"));
    assert!(stderr.contains("# stage=destructive"));
    assert!(stderr.contains("# stage=suspicious"));
    assert!(stderr.contains("# stage=default"));
    assert!(stderr.contains("# decision=Allow"));
}

/// The temporary root is the temporary root, with or without a trailing
/// slash (terraphim-clients#510).
///
/// The shipped allowlist carries the literal entry `rm -rf /tmp/`, so the
/// whole-command comparison used to exempt it before the safety evaluation
/// ran: `rm -rf /tmp/` was allowed while `rm -rf /tmp` was blocked, although
/// the two delete the same thing.
#[test]
fn the_temporary_root_is_blocked_with_or_without_a_trailing_slash() {
    for command in [
        "rm -rf /tmp/",
        "rm -fr /tmp/",
        "rm -rf /var/tmp/",
        "rm -fr /var/tmp/",
        "rm -rf /tmp",
    ] {
        let (code, stdout, stderr) = run_guard(&["--json"], Some(command));
        assert_eq!(code, 0, "the JSON output mode always exits 0");
        let result: serde_json::Value =
            serde_json::from_str(stdout.trim()).expect("expected JSON decision");
        assert_eq!(
            result["decision"], "block",
            "{command:?} deletes the temporary root itself and must be blocked: {stdout} {stderr}"
        );
    }
}

/// The trace shows that the allowlist no longer short-circuits a destructive
/// command (terraphim-clients#510).
#[test]
fn the_allowlist_does_not_short_circuit_the_temporary_root() {
    let (code, stdout, _stderr) = run_guard(&["--explain", "--json"], Some("rm -rf /tmp/"));
    assert_eq!(
        code, 1,
        "a blocked command exits 1 even with --explain, so the trace can gate a pipeline"
    );
    let trace: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("expected JSON trace");
    assert_eq!(trace["decision"], "block");

    let stages = trace["stages"].as_array().expect("stages must be array");
    let allowlist = stages
        .iter()
        .find(|stage| stage["stage"] == "allowlist")
        .expect("the allowlist stage must be reported");
    assert_eq!(
        allowlist["outcome"], "continue",
        "the allowlist must not short-circuit a destructive command: {stages:?}"
    );

    let destructive = stages
        .iter()
        .find(|stage| stage["stage"] == "destructive")
        .expect("the destructive stage must be reported");
    assert_eq!(destructive["outcome"], "block");
}

/// A cleanup inside the temporary root stays allowed (terraphim-clients#510).
#[test]
fn a_cleanup_inside_the_temporary_root_stays_allowed() {
    let (code, stdout, _stderr) = run_guard(&["--json"], Some("rm -rf /tmp/build-cache"));
    assert_eq!(code, 0);
    let result: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("expected JSON decision");
    assert_eq!(
        result["decision"], "allow",
        "a cleanup inside the temporary root must stay allowed: {stdout}"
    );
}

/// The destructive spellings that share no substring with a dictionary entry
/// are recognised by their parsed shape (terraphim-clients#511).
#[test]
fn destructive_spellings_are_recognised_by_their_shape() {
    for command in [
        // the long and reordered recursive deletes
        "rm --recursive --force /",
        "rm -r --force /",
        "rm -R -f /",
        "rm --force --recursive /",
        // the unconditional force push
        "git push origin +main",
        "git push origin main:main --force",
        // find that deletes
        "find . -delete",
        "find . -name '*.rs' -delete",
        "find . -type f -exec rm {} ;",
    ] {
        let (code, stdout, _stderr) = run_guard(&["--json"], Some(command));
        assert_eq!(code, 0, "the JSON output mode always exits 0");
        let result: serde_json::Value =
            serde_json::from_str(stdout.trim()).expect("expected JSON decision");
        assert_eq!(
            result["decision"], "block",
            "{command:?} is destructive and must be blocked: {stdout}"
        );
    }
}

/// Git global options before the subcommand must not bypass the guard
/// (terraphim-clients#658).
#[test]
fn flag_separated_git_global_options_are_blocked() {
    for command in [
        "git -C /tmp/repo reset --hard HEAD",
        "git -C/tmp/repo reset --hard",
        "git -c core.pager=cat reset --hard HEAD~1",
        "git --git-dir=/tmp/repo/.git --work-tree /tmp/repo reset --merge",
        "git -C /tmp/repo reset HEAD --hard",
        "git -C /tmp/repo clean -fd",
        "git -C /tmp/repo checkout -- file.txt",
        "git -C /tmp/repo restore --worktree file.txt",
        "git -C /tmp/repo push --force origin main",
        "git -C /tmp/repo push origin +main",
        "git checkout -b topic && git -C /tmp/repo reset --hard HEAD",
        "env git -C /tmp/repo reset --hard HEAD",
        "GIT_DIR=/tmp/repo/.git git -C /tmp/repo reset --hard HEAD",
        "sudo -n git -C /tmp/repo reset --hard HEAD",
        "git -C /tmp/repo reset --har HEAD",
        "git -C /tmp/repo restore --staged -SW f.txt",
        "git -C /tmp/repo push --force-with-lease -fu origin main",
        "git -C $(echo /tmp/repo) reset --hard HEAD",
        "git -C $( (echo /tmp/repo) ) reset --hard HEAD",
        "git -C $(cd /tmp/repo && pwd) reset --hard HEAD",
        "git -C $(pwd | head -1) reset --hard HEAD",
        "env -u git git -C /tmp/repo reset --hard HEAD",
        "sudo -u git git -C /tmp/repo reset --hard HEAD",
        "sh -c 'git -C /tmp/repo reset --hard HEAD'",
        "bash -c \"git -C /tmp/repo reset --hard HEAD\"",
        "env -S 'git -C /tmp/repo reset --hard HEAD'",
        "git -C /tmp/repo restore --staged --work f.txt",
        "git -C /tmp/repo clean --for",
        "chmod 700 /tmp/file git restore --staged",
        "git -C $(true \")\" ; echo .) reset --hard HEAD",
        "bash -o pipefail -c 'git -C /tmp/repo reset --hard HEAD'",
        "time -p git -C /tmp/repo reset --hard HEAD",
        "nohup -- git -C /tmp/repo reset --hard HEAD",
        "nice --adjustment 5 git -C /tmp/repo reset --hard HEAD",
        "env --argv0 x git -C /tmp/repo reset --hard HEAD",
        "git -C /tmp/repo clean -n --no-d",
    ] {
        let (code, stdout, _stderr) = run_guard(&["--json"], Some(command));
        assert_eq!(code, 0, "the JSON output mode always exits 0");
        let result: serde_json::Value =
            serde_json::from_str(stdout.trim()).expect("expected JSON decision");
        assert_eq!(
            result["decision"], "block",
            "{command:?} is destructive and must be blocked: {stdout}"
        );
    }
}

/// Safe Git operations remain allowed with global options
/// (terraphim-clients#658).
#[test]
fn safe_git_global_option_forms_stay_allowed() {
    for command in [
        "git -C /tmp/repo reset --soft HEAD",
        "git -C /tmp/repo reset --mixed HEAD",
        "git -C /tmp/repo status",
        "git -C /tmp/repo push --force-with-lease origin main",
        "git -C /tmp/repo clean -n",
        "git -C /tmp/repo clean -nd",
        "git -C /tmp/repo checkout -b topic",
        "git -C /tmp/repo restore --staged file.txt",
        "git -C /tmp/repo reset --mi HEAD",
        "git --namespace=foo -C /tmp/repo status",
        "env git -C /tmp/repo status",
        "echo git -C /tmp/repo reset --hard HEAD",
    ] {
        let (code, stdout, _stderr) = run_guard(&["--json"], Some(command));
        assert_eq!(code, 0, "the JSON output mode always exits 0");
        let result: serde_json::Value =
            serde_json::from_str(stdout.trim()).expect("expected JSON decision");
        assert_eq!(
            result["decision"], "allow",
            "{command:?} is safe and must stay allowed: {stdout}"
        );
    }
}

/// The spellings that are safe stay allowed (terraphim-clients#511).
#[test]
fn safe_spellings_stay_allowed() {
    for command in [
        "git push --force-with-lease origin main",
        "git push origin feature",
        "find . -name '*.rs' -print",
        "rm -rf /tmp/build-cache",
        "rm --recursive --force /tmp/build-cache",
    ] {
        let (code, stdout, _stderr) = run_guard(&["--json"], Some(command));
        assert_eq!(code, 0, "the JSON output mode always exits 0");
        let result: serde_json::Value =
            serde_json::from_str(stdout.trim()).expect("expected JSON decision");
        assert_eq!(
            result["decision"], "allow",
            "{command:?} is not destructive and must stay allowed: {stdout}"
        );
    }
}

#[test]
fn skill_scan_walks_a_directory_and_skips_the_memory_helpers() {
    let dir = tempfile::tempdir().unwrap();
    let skill = dir.path().join("skill");
    std::fs::create_dir(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "Never use `op read`.").unwrap();
    std::fs::write(skill.join("op-mem.sh"), "op inject >\"$secrets\"\n").unwrap();
    let (code, _, stderr) = run_guard(&["--skill", dir.path().to_str().unwrap()], None);
    assert_eq!(code, 0, "{stderr}");

    std::fs::write(skill.join("fetch.sh"), "#!/bin/sh\nop read op://fake/i/f\n").unwrap();
    let (code, stdout, _) = run_guard(&["--skill", dir.path().to_str().unwrap(), "--json"], None);
    assert_eq!(code, 1);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["files"][0]["lines"], serde_json::json!([2]));
    assert_eq!(report["files"].as_array().unwrap().len(), 1);
}

#[test]
#[cfg(unix)]
fn scripts_get_no_prose_exemptions_and_linked_directories_are_scanned() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    let skills = dir.path().join("skills");
    std::fs::create_dir(&outside).unwrap();
    std::fs::create_dir(&skills).unwrap();
    std::fs::write(
        outside.join("fetch.sh"),
        "# Never print the token\nTOKEN=$(op read ref)\nssh host '\n  op read ref\n'\n# op read in a comment\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, skills.join("linked")).unwrap();
    std::os::unix::fs::symlink(&skills, outside.join("cycle")).unwrap();

    let (code, stdout, stderr) = run_guard(&["--skill", skills.to_str().unwrap(), "--json"], None);
    assert_eq!(code, 1, "{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["files"].as_array().unwrap().len(), 1);
    assert_eq!(report["files"][0]["lines"], serde_json::json!([2, 3]));
}
