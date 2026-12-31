//! `check-update` and `update` of the real binary beside the receipt that a
//! package writes (terraphim-clients#709). A check installs nothing, so it
//! reports the package manager and succeeds. An update refuses.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

/// An address nothing listens on, so that a regression which reaches the
/// updater cannot contact a release server.
const DEAD_ENDPOINT: &str = "http://127.0.0.1:9";
const GUIDANCE: &str = "[OK] Managed by dpkg; run `sudo apt update && sudo apt upgrade` to update";

struct Install {
    root: TempDir,
    program: PathBuf,
}

/// Copy the binary without this process ever holding a writable descriptor to
/// the copy (#733).
///
/// The tests of this file run on parallel threads and each starts a child. A
/// child forked while this process has the copy open for writing keeps that
/// descriptor until its own exec, and running the copy meanwhile fails with
/// ETXTBSY ("Text file busy"). So a short-lived `cp` child writes the copy.
/// `-p` keeps the mode of the source under any umask, as `std::fs::copy` does.
#[cfg(unix)]
fn copy_program(source: &Path, destination: &Path) {
    let status = Command::new("cp")
        .arg("-p")
        .arg(source)
        .arg(destination)
        .status()
        .expect("run cp");
    assert!(status.success(), "copying the binary failed: {status}");
}

#[cfg(not(unix))]
fn copy_program(source: &Path, destination: &Path) {
    std::fs::copy(source, destination).expect("copy the binary");
}

/// The binary in `<prefix>/bin`, with a receipt when `manager` is given.
fn install(manager: Option<&str>) -> Install {
    let root = TempDir::new().expect("tempdir");
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let program = bin.join("terraphim-grep");
    copy_program(Path::new(env!("CARGO_BIN_EXE_terraphim-grep")), &program);
    if let Some(manager) = manager {
        let receipts = root.path().join("share/terraphim/package-manager.d");
        std::fs::create_dir_all(&receipts).expect("receipt dir");
        std::fs::write(receipts.join("terraphim-grep"), format!("{manager}\n")).expect("receipt");
    }
    Install { root, program }
}

fn run(install: &Install, argument: &str) -> Output {
    Command::new(&install.program)
        .current_dir(install.root.path())
        .env("HOME", install.root.path())
        .env("XDG_CONFIG_HOME", install.root.path().join("config"))
        .env_remove("TERRAPHIM_CONFIG")
        .env("TERRAPHIM_UPDATE_BASE_URL", DEAD_ENDPOINT)
        .env("HTTPS_PROXY", DEAD_ENDPOINT)
        .env("ALL_PROXY", DEAD_ENDPOINT)
        .arg(argument)
        .output()
        .expect("failed to run terraphim-grep")
}

#[test]
fn a_check_reports_the_package_manager_and_succeeds() {
    let install = install(Some("dpkg"));
    for argument in ["check-update", "--check-update"] {
        let output = run(&install, argument);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{argument}: {stderr}");
        assert!(
            stdout.lines().any(|line| line == GUIDANCE),
            "{argument}: {stdout}"
        );
        assert!(!stderr.contains("refused"), "{argument}: {stderr}");
    }
}

#[test]
fn an_update_refuses_and_leaves_the_binary_alone() {
    let install = install(Some("dpkg"));
    let before = std::fs::read(&install.program).expect("read the binary");
    let output = run(&install, "update");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let refusal = format!("terraphim-grep update was refused: {GUIDANCE}");
    assert!(stderr.lines().any(|line| line == refusal), "{stderr}");
    let after = std::fs::read(&install.program).expect("read the binary");
    assert!(before == after, "a refused update changed the binary");
}

/// The contract of terraphim-clients#515: a failed check is not "no update".
#[test]
fn a_failed_check_is_a_failure() {
    let output = run(&install(None), "check-update");
    assert!(!output.status.success(), "a check without a server passed");
}
