//! #608: a command must not wait on the startup update check.
//!
//! `terraphim-agent` checks for an update at start-up. It used to block every
//! command on that HTTPS fetch (ureq, 15s per attempt, three attempts, then a
//! GitHub fallback), so CLI commands and the tests that spawn them depended on
//! network and DNS latency.
//!
//! The update server here is a real TCP listener on loopback that accepts
//! connections and never answers, the worst case for a network that drops
//! replies. `TERRAPHIM_UPDATE_BASE_URL` points the real update client at it.
//! A command that waits on the check cannot finish before the client's own
//! 15s request timeout; one that does not wait finishes in well under a
//! second on an idle machine.

mod support;

use std::io::Read;
use std::net::TcpListener;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use support::binary::agent_binary;
use support::cli_test_env::{create_hermetic_root, set_hermetic_env};

/// The update client's per-request timeout (`terraphim_update::manifest`).
/// A command that blocks on the check cannot complete sooner than this.
const UPDATE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// A loopback server that accepts every connection and never replies.
/// Returns its base URL and a channel that reports each accepted connection.
fn silent_update_server() -> (String, mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let url = format!("http://{}", listener.local_addr().expect("local addr"));
    let (accepted, connections) = mpsc::channel();
    std::thread::spawn(move || {
        // The listener thread owns the sender, so the channel stays connected
        // and a quiet window reads as a timeout, never a disconnection.
        for stream in listener.incoming().map_while(Result::ok) {
            let _ = accepted.send(());
            // Hold the connection open, read and discard, never write.
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut sink = [0u8; 1024];
                while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
            });
        }
    });
    (url, connections)
}

fn roles_list(update_url: &str, skip_check: bool) -> (std::process::Output, Duration) {
    let root = create_hermetic_root().expect("hermetic root");
    let mut cmd = Command::new(agent_binary());
    cmd.args(["roles", "list"]);
    set_hermetic_env(&mut cmd, &root).expect("hermetic env");
    cmd.env("TERRAPHIM_UPDATE_BASE_URL", update_url)
        .env("TERRAPHIM_UPDATE_BACKEND", "r2");
    if skip_check {
        cmd.env("TERRAPHIM_SKIP_UPDATE_CHECK", "1");
    } else {
        cmd.env_remove("TERRAPHIM_SKIP_UPDATE_CHECK");
    }
    let started = Instant::now();
    let output = cmd.output().expect("run terraphim-agent");
    (output, started.elapsed())
}

#[test]
fn a_command_does_not_wait_on_an_unanswered_update_check() {
    let (url, _connections) = silent_update_server();
    let (output, elapsed) = roles_list(&url, false);
    assert!(
        output.status.success(),
        "roles list failed: {:?}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        elapsed < UPDATE_REQUEST_TIMEOUT,
        "roles list took {elapsed:?} with an update server that never answers; \
         it waited on the update check"
    );
}

/// Start `learn hook`, which waits on stdin, so the process outlives its
/// startup update check. Returns the running child.
fn long_lived_agent(update_url: &str, skip_check: bool) -> std::process::Child {
    let root = create_hermetic_root().expect("hermetic root");
    let mut cmd = Command::new(agent_binary());
    cmd.args(["learn", "hook"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    set_hermetic_env(&mut cmd, &root).expect("hermetic env");
    cmd.env("TERRAPHIM_UPDATE_BASE_URL", update_url)
        .env("TERRAPHIM_UPDATE_BACKEND", "r2");
    if skip_check {
        cmd.env("TERRAPHIM_SKIP_UPDATE_CHECK", "1");
    } else {
        cmd.env_remove("TERRAPHIM_SKIP_UPDATE_CHECK");
    }
    cmd.spawn().expect("spawn terraphim-agent learn hook")
}

/// Positive control, then the switch: with the check enabled, a live
/// process contacts the update server; with the switch set, the same
/// process kept alive at least five times as long contacts it never.
#[test]
fn the_off_switch_makes_no_update_request() {
    let (url, connections) = silent_update_server();
    let started = Instant::now();
    let mut enabled = long_lived_agent(&url, false);
    let first_request = connections.recv_timeout(UPDATE_REQUEST_TIMEOUT);
    let to_first_request = started.elapsed();
    enabled.kill().expect("stop enabled agent");
    enabled.wait().expect("reap enabled agent");
    assert!(
        first_request.is_ok(),
        "control: with the check enabled, no update request arrived within \
         {UPDATE_REQUEST_TIMEOUT:?}, so this test could not show the switch works"
    );

    let (url, connections) = silent_update_server();
    let window = (to_first_request * 5).max(Duration::from_secs(1));
    let mut skipped = long_lived_agent(&url, true);
    // Watching for an event that must not happen. The agent is another
    // process and reports no "check skipped" event, and a synthetic clock
    // cannot reach it, so this needs a real window, scaled from the control.
    // The wait ends early, and fails, if a connection arrives.
    let request = connections.recv_timeout(window);
    let still_running = skipped.try_wait().expect("poll agent").is_none();
    skipped.kill().expect("stop agent");
    skipped.wait().expect("reap agent");
    assert!(
        still_running,
        "learn hook exited early; the window proves nothing"
    );
    assert_eq!(
        request,
        Err(mpsc::RecvTimeoutError::Timeout),
        "TERRAPHIM_SKIP_UPDATE_CHECK=1 must not contact the update server \
         (watched for {window:?}; the enabled control's first request came \
         after {to_first_request:?})"
    );
}
