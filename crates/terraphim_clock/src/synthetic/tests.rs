use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::{InvalidScale, State, SyntheticClock};
use crate::{Clock, SystemClock};

/// Liveness bound only: nothing here is expected to take anywhere near it.
const GUARD: Duration = Duration::from_secs(30);
/// Float rounding allowance on scaled readings.
const ROUNDING: Duration = Duration::from_micros(1);
const SEC: Duration = Duration::from_secs(1);

/// Read real time until `span` has passed. Scaled clocks are driven by real
/// time, so testing the scale needs some of it to pass.
fn let_real_time_pass(span: Duration) {
    let start = Instant::now();
    while start.elapsed() < span {
        std::hint::spin_loop();
    }
}

/// Bracket a scaled interval between two real ones. This holds however the
/// thread is scheduled, so it is deterministic on a loaded host.
fn assert_runs_at(clock: &SyntheticClock, scale: f64) {
    let outer = Instant::now();
    let first = clock.now();
    let inner = Instant::now();
    let_real_time_pass(Duration::from_millis(2));
    let inner = inner.elapsed();
    let second = clock.now();
    let outer = outer.elapsed();
    let ran = second - first;
    assert!(
        ran + ROUNDING >= inner.mul_f64(scale) && ran <= outer.mul_f64(scale) + ROUNDING,
        "scale {scale}: ran {ran:?} over a real interval of {inner:?} to {outer:?}"
    );
}

/// Re-anchoring must count the real time up to one instant, and from that same
/// instant onwards.
#[test]
fn re_anchoring_counts_each_real_interval_once() {
    let start = Instant::now();
    let mut state = State {
        offset: SEC,
        anchor: start,
        scale: 1000.0,
        paused: false,
        auto_step: Duration::ZERO,
        next_sleeper: 0,
        sleepers: Vec::new(),
    };

    state.re_anchor_at(start + SEC);

    assert_eq!(state.anchor, start + SEC);
    assert_eq!(state.reading_at(start + SEC), 1001 * SEC);
    assert_eq!(state.reading_at(start + 3 * SEC), 3001 * SEC);
}

/// Run `body` on a thread and return a channel that reports when it returns.
fn on_thread(body: impl FnOnce() + Send + 'static) -> mpsc::Receiver<()> {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        body();
        let _ = done.send(());
    });
    finished
}

#[test]
fn speeds_up() {
    assert_runs_at(&SyntheticClock::with_scale(10.0).unwrap(), 10.0);
}

#[test]
fn slows_down() {
    assert_runs_at(&SyntheticClock::with_scale(0.25).unwrap(), 0.25);
}

#[test]
fn scale_can_change_while_running() {
    let clock = SyntheticClock::new();
    assert_runs_at(&clock, 1.0);
    clock.set_scale(10.0).unwrap();
    assert_runs_at(&clock, 10.0);
    clock.set_scale(0.25).unwrap();
    assert_runs_at(&clock, 0.25);
}

#[test]
fn zero_scale_and_pause_freeze_the_clock() {
    let zero = SyntheticClock::with_scale(0.0).unwrap();
    let paused = SyntheticClock::new();
    paused.pause();
    for clock in [zero, paused, SyntheticClock::paused()] {
        assert!(clock.is_paused());
        let before = clock.now();
        let_real_time_pass(Duration::from_millis(2));
        assert_eq!(clock.now(), before);
    }
}

#[test]
fn resume_restarts_the_clock_at_its_scale() {
    let clock = SyntheticClock::with_scale(10.0).unwrap();
    clock.pause();
    clock.resume();
    assert!(!clock.is_paused());
    assert_runs_at(&clock, 10.0);

    clock.set_scale(0.0).unwrap();
    clock.resume();
    assert_runs_at(&clock, 1.0);
}

#[test]
fn advance_and_step_move_a_frozen_clock_exactly() {
    let clock = SyntheticClock::paused();
    clock.advance(SEC);
    clock.step(2 * SEC);
    assert_eq!(clock.now(), 3 * SEC);
    assert_eq!(clock.now_nanos(), 3_000_000_000);

    let start = clock.now_instant();
    clock.advance(SEC);
    assert_eq!(clock.elapsed(start), SEC);
}

#[test]
fn step_pauses_a_running_clock_but_advance_does_not() {
    let clock = SyntheticClock::new();
    clock.advance(SEC);
    assert!(!clock.is_paused());
    clock.step(SEC);
    assert!(clock.is_paused());
    assert!(clock.now() >= 2 * SEC);
}

#[test]
fn readings_never_go_backwards_across_control_changes() {
    let clock = SyntheticClock::with_scale(1000.0).unwrap();
    let mut last = clock.now();
    for round in 0..200 {
        match round % 5 {
            0 => clock.pause(),
            1 => clock.resume(),
            2 => clock.set_scale(0.001).unwrap(),
            3 => clock.set_scale(1000.0).unwrap(),
            _ => clock.advance(Duration::from_nanos(1)),
        }
        let now = clock.now();
        assert!(now >= last, "round {round}: {now:?} < {last:?}");
        last = now;
    }
}

#[test]
fn rejects_invalid_scales_and_keeps_the_old_one() {
    let clock = SyntheticClock::paused();
    for bad in [-1.0, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(clock.set_scale(bad), Err(InvalidScale(bad)));
    }
    assert!(clock.set_scale(f64::NAN).is_err());
    assert!(SyntheticClock::with_scale(-0.5).is_err());
    assert_eq!(clock.scale().to_bits(), 1.0_f64.to_bits());
}

#[test]
fn extreme_values_saturate_instead_of_panicking() {
    let clock = SyntheticClock::with_scale(f64::MAX).unwrap();
    clock.advance(Duration::MAX);
    clock.advance(Duration::MAX);
    assert_eq!(clock.now(), Duration::MAX);
    assert_eq!(clock.now_nanos(), u64::MAX);
}

#[test]
fn instants_saturate_instead_of_jumping_back() {
    let clock = SyntheticClock::paused();
    let start = clock.now_instant();
    clock.advance(SEC);
    let later = clock.now_instant();
    clock.advance(Duration::MAX);
    assert!(clock.now_instant() > later);
    assert!(clock.elapsed(start) > 99 * 365 * 24 * 3600 * SEC);
}

#[test]
fn auto_step_advances_once_per_reading() {
    let clock = SyntheticClock::paused();
    clock.set_auto_step(SEC);
    assert_eq!(clock.now(), Duration::ZERO);
    assert_eq!(clock.now(), SEC);
    assert_eq!(clock.reading(), 2 * SEC);
    assert_eq!(clock.reading(), 2 * SEC);
}

#[test]
fn a_sleeper_wakes_only_when_the_deadline_is_reached() {
    let clock = SyntheticClock::paused();
    let sleeper = clock.clone();
    let finished = on_thread(move || sleeper.sleep(10 * SEC));
    assert!(clock.wait_for_sleepers(1, GUARD));

    clock.advance(9 * SEC);
    assert_eq!(clock.lock().pending_sleepers(), 1);
    assert_eq!(finished.try_recv(), Err(mpsc::TryRecvError::Empty));

    clock.advance(SEC);
    finished.recv_timeout(GUARD).expect("sleeper woke");
    assert!(clock.lock().sleepers.is_empty());
}

#[test]
fn a_fast_clock_shortens_a_real_sleep() {
    let clock = SyntheticClock::with_scale(1_000_000.0).unwrap();
    let sleeper = clock.clone();
    // 1,000 synthetic seconds are one real millisecond.
    let finished = on_thread(move || sleeper.sleep(1000 * SEC));
    finished.recv_timeout(GUARD).expect("sleeper woke");
    assert!(clock.now() >= 1000 * SEC);
}

#[test]
fn resuming_wakes_a_sleeper_through_running_time() {
    let clock = SyntheticClock::paused();
    let sleeper = clock.clone();
    let finished = on_thread(move || sleeper.sleep(1000 * SEC));
    assert!(clock.wait_for_sleepers(1, GUARD));
    clock.set_scale(1_000_000.0).unwrap();
    clock.resume();
    finished.recv_timeout(GUARD).expect("sleeper woke");
}

#[test]
fn waiting_for_absent_sleepers_reports_failure() {
    let clock = SyntheticClock::paused();
    assert!(!clock.wait_for_sleepers(1, Duration::ZERO));
}

#[test]
fn clones_share_one_clock_across_threads() {
    let clock = SyntheticClock::paused();
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let handle = clock.clone();
                let mut last = Duration::ZERO;
                for _ in 0..1000 {
                    handle.advance(Duration::from_nanos(1));
                    let now = handle.now();
                    assert!(now > last);
                    last = now;
                }
            });
        }
    });
    assert_eq!(clock.now(), Duration::from_nanos(8000));
}

#[test]
fn works_behind_the_trait_object_like_the_system_clock() {
    let clocks: [Box<dyn Clock>; 2] = [
        Box::new(SystemClock::new()),
        Box::new(SyntheticClock::new()),
    ];
    for clock in clocks {
        let start = clock.now_instant();
        clock.sleep(Duration::from_millis(1));
        assert!(clock.elapsed(start) >= Duration::from_millis(1));
    }
}

#[cfg(feature = "tokio")]
mod async_sleep {
    use super::{GUARD, SEC, SyntheticClock};
    use crate::{AsyncClock, Clock, SystemClock};
    use std::time::Duration;

    #[tokio::test]
    async fn async_sleeper_wakes_on_advance() {
        let clock = SyntheticClock::paused();
        let sleeper = clock.clone();
        let task = tokio::spawn(async move { sleeper.sleep_async(10 * SEC).await });
        clock.sleepers_registered(1).await;
        clock.advance(10 * SEC);
        task.await.expect("sleeper task");
    }

    #[tokio::test]
    async fn cancelled_async_sleeper_is_removed() {
        let clock = SyntheticClock::paused();
        let sleeper = clock.clone();
        let task = tokio::spawn(async move { sleeper.sleep_async(10 * SEC).await });
        clock.sleepers_registered(1).await;
        task.abort();
        assert!(task.await.expect_err("aborted").is_cancelled());
        assert!(clock.lock().sleepers.is_empty());
    }

    #[test]
    fn fast_clock_shortens_an_async_sleep() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        let clock = SyntheticClock::with_scale(1_000_000.0).unwrap();
        runtime
            .block_on(async { tokio::time::timeout(GUARD, clock.sleep_async(1000 * SEC)).await })
            .expect("woke within the guard");
        assert!(clock.now() >= 1000 * SEC);
    }

    #[tokio::test]
    async fn system_clock_sleeps_asynchronously() {
        let clock = SystemClock::new();
        clock.sleep_async(Duration::from_millis(1)).await;
        assert!(clock.now() >= Duration::from_millis(1));
    }

    #[cfg(feature = "tokio-test-util")]
    #[tokio::test]
    async fn stays_in_lockstep_with_tokio_paused_time() {
        let clock = SyntheticClock::new();
        clock.pause_with_tokio();
        let base = clock.now();
        let tokio_start = tokio::time::Instant::now();

        let timer = tokio::spawn(tokio::time::sleep(5 * SEC));
        let sleeper = clock.clone();
        let sleep = tokio::spawn(async move { sleeper.sleep_async(5 * SEC).await });
        clock.sleepers_registered(1).await;

        clock.advance_with_tokio(5 * SEC).await;

        sleep.await.expect("clock sleeper");
        timer.await.expect("tokio timer");
        assert_eq!(clock.now() - base, 5 * SEC);
        // Tokio's timer wheel has millisecond resolution, so it may move one
        // tick past the deadline to fire the timer.
        let tokio_ran = tokio_start.elapsed();
        assert!(tokio_ran >= 5 * SEC && tokio_ran <= 5 * SEC + Duration::from_millis(1));
    }
}
