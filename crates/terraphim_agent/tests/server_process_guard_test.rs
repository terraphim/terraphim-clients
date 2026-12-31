//! Regression tests for the real server process lifetime guard.

#![cfg(target_os = "linux")]

use serial_test::serial;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

mod support;
use support::binary::{server_binary_path, skip_without_server};
use support::server_process::ServerProcessGuard;

/// Start a server for the calling test, or `None` when this machine has no
/// server binary.
///
/// CI installs terraphim-ai v1.21.3 before running this suite; a local
/// checkout usually has no server at all, in which case the test skips with
/// the shared notice instead of failing (Refs #466).
fn spawn_server(test: &str) -> Option<ServerProcessGuard> {
    if skip_without_server(test) {
        return None;
    }
    let binary = server_binary_path()
        .expect("server_binary_path must resolve when skip_without_server returned false");
    let port = portpicker::pick_unused_port().expect("find unused server port");
    let mut command = Command::new(binary);
    command
        .args([
            "--config",
            "terraphim_server/default/terraphim_engineer_config.json",
        ])
        .env("TERRAPHIM_SERVER_HOSTNAME", format!("127.0.0.1:{port}"));
    Some(ServerProcessGuard::spawn(&mut command).expect("start terraphim_server through guard"))
}

fn assert_process_exists(pid: u32) {
    assert!(
        Path::new(&format!("/proc/{pid}")).exists(),
        "guarded server process {pid} exited before its lifetime could be tested"
    );
}

fn assert_process_reaped(pid: u32) {
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "guarded server process {pid} still exists after guard drop"
    );
}

#[test]
#[serial]
fn drop_stops_and_reaps_server() {
    let Some(server) = spawn_server("drop_stops_and_reaps_server") else {
        return;
    };
    let pid = server.id();
    assert_process_exists(pid);

    drop(server);

    assert_process_reaped(pid);
}

#[test]
#[serial]
fn leader_exit_is_observed_without_reaping_before_drop() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "exit 23"]);
    let server = ServerProcessGuard::spawn(&mut command).expect("start short-lived leader");
    let pid = server.id();
    let status = server
        .wait_exit(Duration::from_secs(5))
        .expect("leader did not exit");

    assert_eq!(status.code(), Some(23));
    let proc_status = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .expect("leader remains present until guard drop");
    assert!(
        proc_status.lines().any(|line| line == "State:\tZ (zombie)"),
        "leader was reaped before group shutdown:\n{proc_status}"
    );

    drop(server);
    assert_process_reaped(pid);
}

/// A health answer that arrives after the start-up guard is not readiness.
#[test]
#[serial]
fn readiness_guard_bounds_a_stalled_health_probe() {
    const GUARD: Duration = Duration::from_secs(1);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback listener");
    let port = listener.local_addr().expect("listener address").port();
    let (requested, request) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept health probe");
        let mut buffer = [0u8; 1024];
        assert!(stream.read(&mut buffer).expect("read health probe") > 0);
        requested.send(()).expect("report health probe");
        // Withhold the answer until the prober hangs up, or for a whole guard
        // since the connection was accepted. Either way it is then too late.
        stream
            .set_read_timeout(Some(GUARD))
            .expect("bound the withheld answer");
        let _ = stream.read(&mut buffer);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    });
    // A real leader that stays alive: `cat` blocks on the pipe it is given.
    let mut command = Command::new("cat");
    command.stdin(Stdio::piped());

    let error = ServerProcessGuard::spawn_ready(&mut command, port, GUARD)
        .err()
        .expect("a late health answer must not count as ready");

    assert_eq!(error.kind(), ErrorKind::TimedOut, "{error}");
    request.try_recv().expect("the listener saw the probe");
}

#[test]
#[serial]
fn panic_unwinding_stops_and_reaps_server() {
    if skip_without_server("panic_unwinding_stops_and_reaps_server") {
        return;
    }
    let mut pid = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let server = spawn_server("panic_unwinding_stops_and_reaps_server")
            .expect("server binary was resolved before this test started");
        pid = Some(server.id());
        assert_process_exists(server.id());
        panic!("exercise guard drop during panic unwinding");
    }));

    assert!(result.is_err(), "test closure must panic");
    assert_process_reaped(pid.expect("server started before panic"));
}
