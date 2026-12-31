// Each integration-test binary that includes this module uses a different
// subset: `server_process_guard_test` uses `id`, `wait_exit` and `spawn_ready`,
// the server suites `spawn_ready`, and `ci_guards` only `ExitWatch`. A per-binary view
// therefore reports live items as dead. Moving the module into a
// `terraphim_agent` test-support crate, taken as a dev-dependency, would remove
// this.
#![allow(dead_code)]

//! Process ownership and readiness for tests that start real servers.
//!
//! Nothing here sleeps to synchronise (see
//! `docs/engineering/synthetic-time-testing.md`): process exit is an event
//! delivered by a blocking `waitid`, and readiness is an answered health probe.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
/// Time the leader is given to exit on `SIGTERM`.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// How long to wait for the leader to exit between two health probes.
const PROBE_INTERVAL: Duration = Duration::from_millis(50);
/// Longest one probe may take to connect, within the start-up guard.
const CONNECT_CAP: Duration = Duration::from_secs(1);
/// Longest one probe may block on a write or a read, within the start-up guard.
const IO_CAP: Duration = Duration::from_secs(5);
/// Bytes of server output kept for failure messages.
const OUTPUT_TAIL: usize = 64 * 1024;

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
}

/// The leader's exit status, published once by the watcher thread.
type ExitCell = Arc<(Mutex<Option<ExitStatus>>, Condvar)>;

/// Watches a child without reaping it.
///
/// `WNOWAIT` keeps an exited child as a zombie, reserving its PID (and, for a
/// group leader, the process-group identity) until the owner calls
/// `Child::wait`.
pub struct ExitWatch {
    cell: ExitCell,
    watcher: Option<JoinHandle<()>>,
}

impl ExitWatch {
    pub fn new(pid: u32) -> Self {
        let cell: ExitCell = Arc::default();
        let published = Arc::clone(&cell);
        let watcher = thread::spawn(move || {
            if let Some(status) = block_until_exit(pid) {
                let (status_slot, changed) = &*published;
                *status_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(status);
                changed.notify_all();
            }
        });
        Self {
            cell,
            watcher: Some(watcher),
        }
    }

    /// Wait up to `bound` for the child to exit; returns as soon as it does.
    pub fn wait(&self, bound: Duration) -> Option<ExitStatus> {
        let (status_slot, changed) = &*self.cell;
        let status = status_slot.lock().unwrap_or_else(PoisonError::into_inner);
        let (status, _) = changed
            .wait_timeout_while(status, bound, |status| status.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        *status
    }

    /// Wait for the watcher to finish. Call once the child has exited or been
    /// killed, and before reaping it.
    pub fn join(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

fn block_until_exit(pid: u32) -> Option<ExitStatus> {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    loop {
        // SAFETY: `info` points to writable storage and waitid initialises it
        // when reporting a child state. WNOWAIT deliberately leaves the child
        // waitable for the final `Child::wait`.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if result == 0 {
            break;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return None;
        }
    }
    // SAFETY: waitid returned successfully without WNOHANG, so the siginfo
    // storage is initialised and describes an exited child.
    let info = unsafe { info.assume_init() };
    Some(exit_status_from_siginfo(&info))
}

/// The most recent output of a server, drained so that it can never block on a
/// full pipe.
#[derive(Clone, Default)]
struct OutputTail(Arc<Mutex<Vec<u8>>>);

impl OutputTail {
    fn drain(&self, mut source: impl Read + Send + 'static) -> JoinHandle<()> {
        let tail = self.clone();
        thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(read @ 1..) = source.read(&mut buffer) {
                let mut kept = tail.0.lock().unwrap_or_else(PoisonError::into_inner);
                kept.extend_from_slice(&buffer[..read]);
                let excess = kept.len().saturating_sub(OUTPUT_TAIL);
                kept.drain(..excess);
            }
        })
    }

    fn text(&self) -> String {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&kept).into_owned()
    }
}

/// Owns a test server and guarantees that its whole process group is stopped.
///
/// Every real `terraphim_server` started by the agent integration tests must go
/// through this type. A separate process group prevents descendants from
/// surviving cancellation, while `Drop` also covers test panic unwinding.
pub struct ServerProcessGuard {
    child: Child,
    exit: ExitWatch,
    output: OutputTail,
    drains: Vec<JoinHandle<()>>,
}

impl ServerProcessGuard {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command.process_group(0);
        let mut child = command.spawn()?;
        let output = OutputTail::default();
        let mut drains = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            drains.push(output.drain(stdout));
        }
        if let Some(stderr) = child.stderr.take() {
            drains.push(output.drain(stderr));
        }
        let exit = ExitWatch::new(child.id());
        Ok(Self {
            child,
            exit,
            output,
            drains,
        })
    }

    /// Spawn a server listening on `127.0.0.1:port` and return once its health
    /// endpoint answers. `terraphim_server` builds and indexes its role graphs
    /// before it binds, so a healthy server is also an indexed one.
    ///
    /// `guard` only turns a hang into a failure; a healthy start never comes
    /// near it. Each suite passes its own bound so none of them is loosened.
    pub fn spawn_ready(command: &mut Command, port: u16, guard: Duration) -> io::Result<Self> {
        let server = Self::spawn(command)?;
        server.wait_until_healthy(port, guard)?;
        Ok(server)
    }

    fn wait_until_healthy(&self, port: u16, guard: Duration) -> io::Result<()> {
        let deadline = Instant::now() + guard;
        loop {
            // Check for an exit first: a dead server must not be mistaken for
            // ready because something else answers on its port.
            let pause = deadline.saturating_duration_since(Instant::now());
            if let Some(status) = self.wait_exit(pause.min(PROBE_INTERVAL)) {
                return Err(io::Error::other(format!(
                    "server exited during start-up with {status}:\n{}",
                    self.output_tail()
                )));
            }
            let healthy = is_healthy(port, deadline);
            // The deadline comes first: a late answer is not readiness.
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "server on port {port} not healthy within {guard:?}:\n{}",
                        self.output_tail()
                    ),
                ));
            }
            if healthy {
                return Ok(());
            }
        }
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Wait up to `bound` for the leader to exit, without reaping it.
    pub fn wait_exit(&self, bound: Duration) -> Option<ExitStatus> {
        self.exit.wait(bound)
    }

    /// The last output of the server, if its streams were piped.
    pub fn output_tail(&self) -> String {
        self.output.text()
    }

    fn signal_group(&self, signal: i32) {
        let group = -(self.child.id() as i32);
        // SAFETY: `kill` is called with a process-group id created by
        // `process_group(0)` and a standard POSIX signal number.
        unsafe {
            kill(group, signal);
        }
    }
}

/// One `GET /health` over a fresh loopback connection, giving up at `deadline`.
/// Plain sockets, so that it can be called from both sync and async tests.
fn is_healthy(port: u16, deadline: Instant) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let probe = || -> io::Result<bool> {
        let mut stream = TcpStream::connect_timeout(&address, budget(deadline, CONNECT_CAP)?)?;
        stream.set_write_timeout(Some(budget(deadline, IO_CAP)?))?;
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
        // Not `read_exact`: each of its reads would get the whole timeout again.
        let mut status = [0u8; 12];
        let mut filled = 0;
        while filled < status.len() {
            stream.set_read_timeout(Some(budget(deadline, IO_CAP)?))?;
            match stream.read(&mut status[filled..]) {
                Ok(0) => return Ok(false),
                Ok(read) => filled += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(&status == b"HTTP/1.1 200")
    };
    probe().unwrap_or(false)
}

/// Time left before `deadline`, at most `cap`. An error once it has passed,
/// since a socket rejects a zero timeout.
fn budget(deadline: Instant, cap: Duration) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(remaining.min(cap))
}

fn exit_status_from_siginfo(info: &libc::siginfo_t) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;

    let code = info.si_code;
    let status = unsafe { info.si_status() };
    let raw = match code {
        libc::CLD_EXITED => status << 8,
        libc::CLD_KILLED => status,
        libc::CLD_DUMPED => status | 0x80,
        _ => status << 8,
    };
    ExitStatus::from_raw(raw)
}

impl Drop for ServerProcessGuard {
    fn drop(&mut self) {
        self.signal_group(SIGTERM);
        // Returns as soon as the leader exits. The leader is still a zombie
        // here, so the group id is still ours when the stragglers are killed.
        let _ = self.exit.wait(SHUTDOWN_GRACE);
        self.signal_group(SIGKILL);
        self.exit.join();
        let _ = self.child.wait();
        for drain in self.drains.drain(..) {
            let _ = drain.join();
        }
    }
}
