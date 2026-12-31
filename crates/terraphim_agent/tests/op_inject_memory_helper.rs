//! Lifecycle tests for `scripts/op-inject-memory.sh`, run for real on the
//! platform's memory filesystem with a copy of the helper made in a temp dir whose two `op` lines call the
//! real `cat` binary, which copies the template. The committed helper always
//! runs `op inject` and has no option or variable that changes the renderer;
//! the copy also honours a test-only `OP_INJECT_MEMORY_BASE`, which the
//! committed helper ignores. The helper's `PATH` holds only the system tools
//! listed here, never `op`, so no 1Password account or secret can be involved.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

const TEMPLATE: &str = "TOKEN={{ op://fake/item/field }}\n";

/// The committed helper, which always renders with `op inject`.
fn committed_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/op-inject-memory.sh")
}

/// A temporary copy of the helper, removed when this value is dropped.
struct TestScript {
    _dir: TempDir,
    path: PathBuf,
}

impl TestScript {
    fn path(&self) -> &Path {
        &self.path
    }
}

/// A copy of the helper whose `op` lookup and `op inject` call use `cat`, a
/// real system binary, so the lifecycle runs without `op` and without a mock.
fn script() -> TestScript {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("op-inject-memory.sh");
    let source = fs::read_to_string(committed_script()).unwrap();
    let check = "command -v op >/dev/null 2>&1 || die 69";
    let render = r#"op inject <&9 9<&- >"$rendered""#;
    let bases = r#"    bases=("${XDG_RUNTIME_DIR:-}" /dev/shm)"#;
    let test_bases = r#"    if [ -n "${OP_INJECT_MEMORY_BASE:-}" ]; then
        bases=("$OP_INJECT_MEMORY_BASE")
    else
        bases=("${XDG_RUNTIME_DIR:-}" /dev/shm)
    fi"#;
    assert_eq!(source.matches(check).count(), 1, "op lookup line");
    assert_eq!(source.matches(render).count(), 1, "op inject line");
    assert_eq!(source.matches(bases).count(), 1, "Linux base line");
    assert!(
        !source.contains("OP_INJECT_MEMORY_BASE"),
        "the committed helper must ignore OP_INJECT_MEMORY_BASE"
    );
    let copied = source
        .replace(check, "command -v cat >/dev/null 2>&1 || die 69")
        .replace(render, r#"cat <&9 9<&- >"$rendered""#)
        .replace(bases, test_bases);
    fs::write(&path, copied).unwrap();
    TestScript { _dir: dir, path }
}

/// A `PATH` directory linking to the named system tools and nothing else.
fn tool_path(tools: &[&str]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for tool in tools {
        let real = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
            .iter()
            .map(|at| Path::new(at).join(tool))
            .find(|path| path.exists())
            .unwrap_or_else(|| panic!("{tool} is not installed"));
        symlink(real, dir.path().join(tool)).unwrap();
    }
    dir
}

fn make_fifo(path: &Path) {
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success());
}

fn send(signal: &str, process: u32) {
    let status = Command::new("kill")
        .args(["-s", signal, &process.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::File;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};

    use tempfile::TempDir;

    use super::{
        TEMPLATE, TestScript, committed_script, fs, make_fifo, script, send, text, tool_path,
    };

    const TOOLS: &[&str] = &[
        "cat", "chmod", "mkdir", "mktemp", "readlink", "rm", "rmdir", "sh", "stat", "uname",
    ];

    const MARK: &str = ": >\"$MARKERS/consumer-ran\"";

    struct Fixture {
        /// The helper's whole `PATH`.
        tools: TempDir,
        /// Holds FIFOs and markers.
        markers: TempDir,
        /// The only memory-backed directory the helper may use.
        base: TempDir,
        /// The test copy of the helper.
        script: TestScript,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                tools: tool_path(TOOLS),
                markers: tempfile::tempdir().unwrap(),
                base: tempfile::tempdir_in("/dev/shm").unwrap(),
                script: script(),
            }
        }

        /// The given helper with exactly the given arguments.
        fn helper_for(&self, script: &Path, args: &[&str]) -> Command {
            // A test runner may ignore these signals, and a shell cannot then
            // trap them, so `env` restores their default actions.
            let mut command = Command::new("/usr/bin/env");
            command
                .args(["--default-signal=HUP,INT,QUIT,TERM", "/bin/bash"])
                .arg(script)
                .args(args)
                .env("PATH", self.tools.path())
                .env("OP_INJECT_MEMORY_BASE", self.base.path())
                .env("MARKERS", self.markers.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            command
        }

        /// The test copy of the helper with exactly the given arguments.
        fn helper(&self, args: &[&str]) -> Command {
            self.helper_for(self.script.path(), args)
        }

        fn command(&self, consumer: &[&str]) -> Command {
            let mut command = self.helper(&[]);
            command.args(consumer);
            command
        }

        fn run(&self, mut command: Command) -> Output {
            let mut child = command.spawn().unwrap();
            // The helper may refuse before reading its input.
            let _ = child.stdin.take().unwrap().write_all(TEMPLATE.as_bytes());
            child.wait_with_output().unwrap()
        }

        fn sh(&self, script: &str) -> Output {
            self.run(self.command(&["sh", "-c", script]))
        }

        fn marker(&self) -> PathBuf {
            self.markers.path().join("consumer-ran")
        }

        fn fifo(&self, name: &str) -> PathBuf {
            let path = self.markers.path().join(name);
            make_fifo(&path);
            path
        }

        fn leftovers(&self) -> Vec<String> {
            fs::read_dir(self.base.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        }
    }

    #[test]
    fn success_preserves_output_and_leaves_nothing() {
        let fixture = Fixture::new();
        let output = fixture.sh("cat; echo diagnostic >&2");
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        assert_eq!(text(&output.stdout), TEMPLATE);
        assert_eq!(text(&output.stderr), "diagnostic\n");
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn the_committed_helper_requires_op() {
        let fixture = Fixture::new();
        let command = fixture.helper_for(&committed_script(), &["sh", "-c", MARK]);
        let output = fixture.run(command);
        assert_eq!(output.status.code(), Some(69));
        assert_eq!(
            text(&output.stderr),
            "op-inject-memory: refusing: the 1Password CLI is not installed\n"
        );
        assert!(!fixture.marker().exists());
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn rendered_file_is_private_and_consumer_scratch_files_are_removed() {
        let fixture = Fixture::new();
        let output = fixture.sh(concat!(
            "file=$(readlink /proc/$$/fd/0); dir=${file%/*}; ",
            "stat -c '%a %n' \"$dir\" \"$file\"; ",
            "mkdir \"$dir/sub\" && : >\"$dir/sub/scratch\" && chmod 000 \"$dir/sub\"",
        ));
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        let report = text(&output.stdout);
        let base = fixture.base.path().display();
        assert!(
            report.starts_with(&format!("700 {base}/op-inject.")),
            "{report}"
        );
        assert!(report.contains("\n600 "), "{report}");
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn consumer_failure_status_is_preserved() {
        let fixture = Fixture::new();
        let output = fixture.sh("exit 7");
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn cleanup_failure_is_reported_without_hiding_the_consumer_status() {
        for (consumer_status, expected) in [(0, 70), (5, 5)] {
            let fixture = Fixture::new();
            // A read-only base stops the private directory being removed.
            let output = fixture.sh(&format!(
                "chmod 500 \"$OP_INJECT_MEMORY_BASE\"; exit {consumer_status}"
            ));
            fs::set_permissions(fixture.base.path(), fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(output.status.code(), Some(expected));
            assert!(text(&output.stderr).contains("could not remove"));
        }
    }

    #[test]
    fn failed_rendering_stops_before_the_consumer_and_hides_its_errors() {
        let fixture = Fixture::new();
        let mut command = fixture.command(&["sh", "-c", MARK]);
        // Reading a directory makes the renderer itself fail, with a message.
        command.stdin(File::open(fixture.markers.path()).unwrap());
        let output = command.spawn().unwrap().wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stdout), "");
        assert_eq!(
            text(&output.stderr),
            "op-inject-memory: op inject failed; the consumer was not started\n"
        );
        assert!(!fixture.marker().exists());
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn refuses_without_a_memory_filesystem() {
        let fixture = Fixture::new();
        let disk = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let kind = Command::new("stat")
            .args(["-f", "-c", "%T"])
            .arg(disk.path())
            .output()
            .unwrap();
        assert!(
            !["tmpfs\n", "ramfs\n"].contains(&text(&kind.stdout)),
            "this test needs the target directory on persistent disk"
        );
        for base in [disk.path(), Path::new("/nonexistent")] {
            let mut command = fixture.command(&["sh", "-c", MARK]);
            command.env("OP_INJECT_MEMORY_BASE", base);
            let output = fixture.run(command);
            assert_eq!(output.status.code(), Some(69));
            assert!(text(&output.stderr).contains("refusing"));
            assert!(!fixture.marker().exists(), "nothing renders");
            assert!(!fixture.marker().exists());
        }
        assert_eq!(fs::read_dir(disk.path()).unwrap().count(), 0);
    }

    #[test]
    fn signals_stop_the_consumer_group_and_remove_the_directory() {
        for (signal, number) in [("HUP", 1), ("INT", 2), ("QUIT", 3), ("TERM", 15)] {
            let fixture = Fixture::new();
            let fifo = fixture.fifo("block");
            // The grandchild blocks for ever on the FIFO and holds stdout open.
            let mut command = fixture.command(&[
                "sh",
                "-c",
                "cat \"$1\" & echo ready; wait",
                "sh",
                fifo.to_str().unwrap(),
            ]);
            command.stderr(Stdio::inherit());
            let mut child = command.spawn().unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(TEMPLATE.as_bytes())
                .unwrap();
            let mut stdout = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            assert_eq!(line, "ready\n");

            send(signal, child.id());
            // End of file means no descendant of the consumer survived.
            stdout.read_to_string(&mut line).unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(128 + number));
            assert_eq!(fixture.leftovers(), Vec::<String>::new());
        }
    }

    #[test]
    fn a_signal_during_rendering_never_starts_the_consumer() {
        let fixture = Fixture::new();
        let mut child = fixture.command(&["sh", "-c", MARK]).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // More than a pipe holds, so this returns only once the renderer is
        // reading. The pipe stays open, so the renderer cannot finish.
        stdin.write_all(&vec![b'x'; 1 << 20]).unwrap();
        send("TERM", child.id());
        assert_eq!(child.wait().unwrap().code(), Some(143));
        drop(stdin);
        assert!(!fixture.marker().exists());
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn background_descendants_do_not_outlive_a_successful_consumer() {
        let fixture = Fixture::new();
        fixture.fifo("block");
        // `output` returns only once the background reader has closed stdout.
        let output = fixture.sh("cat \"$MARKERS/block\" & exit 0");
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn stale_directories_of_dead_runs_are_swept() {
        let fixture = Fixture::new();
        let mut finished = Command::new("true").spawn().unwrap();
        let dead = finished.id();
        finished.wait().unwrap();
        let stale = format!("op-inject.{dead}.abcdefgh");
        let live = format!("op-inject.{}.abcdefgh", std::process::id());
        let unrelated = "op-inject.notes".to_string();
        for name in [&stale, &live, &unrelated] {
            let dir = fixture.base.path().join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("rendered"), "left over").unwrap();
        }
        let output = fixture.sh("true");
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        let mut left = fixture.leftovers();
        left.sort();
        let mut expected = vec![live, unrelated];
        expected.sort();
        assert_eq!(left, expected);
    }

    #[test]
    fn a_stopped_consumer_is_killed_rather_than_waited_for() {
        let fixture = Fixture::new();
        let output = fixture.sh("kill -STOP $$");
        assert_eq!(output.status.code(), Some(137), "{}", text(&output.stderr));
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};

    use super::{TEMPLATE, fs, make_fifo, script, send, text, tool_path};

    const TOOLS: &[&str] = &[
        "awk",
        "cat",
        "chmod",
        "hdiutil",
        "mkdir",
        "mktemp",
        "mount",
        "newfs_hfs",
        "rm",
        "rmdir",
        "sh",
        "stat",
        "umount",
        "uname",
    ];

    /// Prints the modes of the volume and the rendered file, then the mounts
    /// and disk images.
    const REPORT: &str = concat!(
        "stat -f %Lp \"$TMPDIR\"/op-inject.*/ram \"$TMPDIR\"/op-inject.*/ram/rendered; ",
        "mount; hdiutil info; ",
    );

    /// The device mounted for the run whose work directory is under `tmp`.
    fn mounted_under<'a>(mounts: &'a str, tmp: &str) -> Option<&'a str> {
        let at = format!(" on {tmp}/op-inject.");
        mounts
            .lines()
            .find(|line| line.contains(&at) && line.contains("/ram ("))
            .and_then(|line| line.split_whitespace().next())
    }

    /// Whether `hdiutil info` lists the device under a `ram://` image.
    fn is_ram_device(info: &str, device: &str) -> bool {
        let mut ram = false;
        for line in info.lines() {
            if line.starts_with('=') {
                ram = false;
            } else if line.starts_with("image-path") {
                ram = line.contains("ram://");
            } else if ram && line.split_whitespace().next() == Some(device) {
                return true;
            }
        }
        false
    }

    fn system(program: &str, args: &[&str]) -> String {
        let output = Command::new(program).args(args).output().unwrap();
        assert!(output.status.success(), "{program} failed");
        String::from_utf8(output.stdout).unwrap()
    }

    // One test, so that no sibling run can reuse a device number while this
    // one checks that it was released.
    #[test]
    fn ram_disk_is_created_verified_detached_and_removed() {
        let tools = tool_path(TOOLS);
        let markers = tempfile::tempdir().unwrap();
        let fifo = markers.path().join("block");
        make_fifo(&fifo);
        let helper = script();

        for (ending, signal, expected) in [
            ("cat", false, 0),
            ("exit 7", false, 7),
            ("echo ready; exec cat \"$1\"", true, 143),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            // `/var` is a link to `/private/var`, which `mount` reports.
            let tmp_path = fs::canonicalize(tmp.path()).unwrap();
            let tmp_name = tmp_path.to_str().unwrap();
            let mut child = Command::new("/bin/bash")
                .arg(helper.path())
                .args(["sh", "-c"])
                .arg(format!("{REPORT}{ending}"))
                .args(["sh", fifo.to_str().unwrap()])
                .env("PATH", tools.path())
                .env("TMPDIR", &tmp_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(TEMPLATE.as_bytes())
                .unwrap();
            let mut stdout = BufReader::new(child.stdout.take().unwrap());
            let mut report = String::new();
            if signal {
                while !report.ends_with("\nready\n") {
                    assert_ne!(stdout.read_line(&mut report).unwrap(), 0, "{report}");
                }
                send("TERM", child.id());
            }
            stdout.read_to_string(&mut report).unwrap();
            let output = child.wait_with_output().unwrap();

            // A failed detach would turn success into status 70 and be named
            // on standard error.
            assert_eq!(output.status.code(), Some(expected), "{report}");
            assert_eq!(text(&output.stderr), "");
            assert!(!text(&output.stderr).contains("could not"));
            assert!(report.starts_with("700\n600\n"), "{report}");
            let device = mounted_under(&report, tmp_name).expect(&report);
            assert!(is_ram_device(&report, device), "{report}");
            if expected == 0 {
                assert!(report.ends_with(TEMPLATE), "{report}");
            }

            let info = system("/usr/bin/hdiutil", &["info"]);
            assert!(!is_ram_device(&info, device), "{info}");
            assert_eq!(mounted_under(&system("/sbin/mount", &[]), tmp_name), None);
            assert_eq!(fs::read_dir(&tmp_path).unwrap().count(), 0);
        }
    }
}
