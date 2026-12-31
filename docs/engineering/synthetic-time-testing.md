# Events first, synthetic time second

The standard for every test in Terraphim Rust and Blood code.

## 1. Wait for the event

Never sleep to synchronise. A sleep is either too short (flaky on a loaded
host) or too long (slow everywhere).

| Waiting for | Wait on |
|---|---|
| A server to start | A readiness probe that answers, with child exit as the fast failure |
| A port | The bound address reported by the process or listener |
| Another thread or task | A channel, `oneshot`, `Notify`, condition variable or `join` |
| A child process to act | A line on its pipe, a FIFO, or its exit |
| Something that must *not* happen | An event proving the producer is done, then `try_recv` |

Every such wait has **one generous guard bound**. The guard only turns a hang
into a failure; it is never tuned to make a test pass, and a healthy run never
comes near it. When a probe has no event to block on, wait between probes on an
event that would end the loop early (in `terraphim_agent` tests,
`ServerProcessGuard::wait_exit`), not on a sleep.

The shared helper for real servers is
`crates/terraphim_agent/tests/support/server_process.rs`
(`ServerProcessGuard::spawn_ready`).

For "must not happen", a real-time window (`recv_timeout(window)` expecting the
timeout) is the last resort: only where no completion event exists and no
synthetic clock can reach, such as a spawned process (see
`startup_update_check.rs`). Say why in a comment.

## 2. When time is the subject, use a synthetic clock

Time budgets, back-off, expiry, schedules and rate limits are about time. Code
under test takes a clock; tests hand it a synthetic one and run it like the
clock of a real-time game.

Rules:

- Production code takes the clock as a parameter; the default is the real one.
- Only tests construct a synthetic clock.
- Assert exact values from a frozen clock. Never assert that real elapsed time
  is under some number to prove speed.
- A synthetic clock stops at the process boundary. A spawned binary keeps real
  time, so test it with events (section 1).

### Vocabulary

| Concept | Rust (`terraphim_clock`) | Blood (`std.sys.Clock`) |
|---|---|---|
| Live | `SystemClock` | `Clock.Live` (never in a test) |
| Fixed at zero | `SyntheticClock::paused()`, left alone | `Clock.Fixed` |
| Frozen, moved by hand | `SyntheticClock::paused()` | `Clock.Test` |
| Jump forward | `advance(d)` | `Clock.Test.advance(d)`; `sleep(d)` also advances |
| Frame-step (pause, then jump) | `step(d)` | `Clock.Test.advance(d)` (always frozen) |
| Tick on every reading | `set_auto_step(t)` | `Clock.Test.set_step(t)` |
| Read without ticking | `reading()` | `Clock.Test.reading()` |
| Speed up, slow down | `set_scale(s)`: `s > 1.0` faster, `0.0 < s < 1.0` slower, relative to real time | No wall-time scale. Scale the tick: `set_step(base_tick * percent / 100)` |
| Pause, resume | `pause()`, `resume()`; a scale of `0.0` also pauses | A zero step is paused |

`step` and `set_step` are different things despite the names: Rust `step(d)` is
one manual jump, Blood `set_step(t)` is the automatic tick (Rust
`set_auto_step`).

Blood has no built-in percentage speed. The convention is a small test-only
helper, so that 100 is the base tick, 200 runs twice as fast and 0 is frozen:

```blood
priv fn test_clock_speed(percent: u64) needs { std.sys.Clock.TestControl } {
    std.sys.Clock.Test.set_step(std.time.nanos(160 * percent))
}

provide { std.sys.Clock.Test } {
    test_clock_speed(100)   // 16,000 ns per reading
    // ... code under test that declares `needs { std.sys.Clock }`
}
```

### Rust

```rust
use terraphim_clock::{AsyncClock, Clock, SyntheticClock};

// Sync: a sleeper on another thread.
let clock = SyntheticClock::paused();
let sleeper = clock.clone();
let thread = std::thread::spawn(move || sleeper.sleep(Duration::from_secs(10)));
assert!(clock.wait_for_sleepers(1, GUARD)); // event first, then time
clock.advance(Duration::from_secs(10));
thread.join().unwrap();

// Async, in lockstep with tokio's paused time.
let clock = SyntheticClock::new();
clock.pause_with_tokio();                 // current-thread runtime
let sleeper = clock.clone();
let task = tokio::spawn(async move { sleeper.sleep_async(Duration::from_secs(5)).await });
clock.sleepers_registered(1).await;
clock.advance_with_tokio(Duration::from_secs(5)).await;
task.await.unwrap();
```

Always wait for the sleeper to register before advancing; otherwise the advance
can happen first and the sleeper waits for a time nobody will move to.

Features of `terraphim_clock`: `tokio` adds `AsyncClock`; `tokio-test-util`
adds the lockstep helpers and must be enabled from dev-dependencies only.

Code that only uses `tokio::time` needs no new clock: use
`tokio::time::pause` and `advance` (or `start_paused = true`) directly; both need
tokio's `test-util` feature. Tokio's
timers have millisecond resolution, so an auto-advance can land 1 ms past a
deadline. A *running* synthetic clock follows real time, so do not combine it
with a paused tokio runtime; pause both.

`terraphim_clock` is not published yet. Publish it before a published crate
takes it as a normal dependency.

## Enforcement

`bash ./scripts/ci/check-test-sleeps.sh` runs `terraphim-grep --rule
.terraphim/rules/no-test-sleeps.json`, built from the checkout. Both CI
workflows run it. To run it before each commit:

```bash
git config core.hooksPath .githooks
```

Git runs the hook only if `.githooks/pre-commit` is executable. Make it
executable if your clone has it without that permission.

The check fails on any finding that is not in `.ci/test-sleep-allowlist.txt`, and on
any entry there that no longer matches: the list is the backlog and only
shrinks. It also fails if the search is incomplete, or if a Rust file is too
large to search or does not tokenise.

Test code is every Rust file under a `tests/` directory or named `tests.rs`,
`test.rs`, `*_test.rs` or `*_tests.rs`, plus `#[cfg(test)]` and `#[test]` items
elsewhere. In it, the check flags:

- a call of `sleep` or `sleep_until`, however it is pathed or split over lines;
- an import of either from a `thread`, `time` or `task` module;
- a call through a name such an import renamed it to, wherever in the same file
  the `use` is;
- a shell `sleep` with a duration inside a string literal;
- in Blood tests, `Clock.Live` and sleeps.

Method calls such as `clock.sleep(..)` are allowed. The check reads one file at
a time and does not resolve names, so it does **not** see:

- a sleep behind a helper in production code, or a re-export from another file;
- a sleep function used as a value (`let wait = thread::sleep; wait(d)`);
- a module declared `#[cfg(test)] mod name;` whose file name is not a test name;
- a sleep in a script that a test runs.
