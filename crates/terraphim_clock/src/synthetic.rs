use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::Clock;

/// Upper bound on one real wait, so that very small scales cannot overflow.
const MAX_REAL_WAIT: Duration = Duration::from_secs(3600);

/// A scale that is negative, infinite or not a number.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InvalidScale(pub f64);

impl std::fmt::Display for InvalidScale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "clock scale must be finite and not negative, got {}",
            self.0
        )
    }
}

impl std::error::Error for InvalidScale {}

fn checked_scale(scale: f64) -> Result<f64, InvalidScale> {
    if scale.is_finite() && scale >= 0.0 {
        Ok(scale)
    } else {
        Err(InvalidScale(scale))
    }
}

/// A clock under the test's control, like the clock of a real-time game.
///
/// Clones share one clock, so a test keeps one handle and gives another to the
/// code under test.
///
/// * `scale > 1.0` runs faster than real time, `0.0 < scale < 1.0` slower.
/// * A scale of `0.0` and [`pause`](Self::pause) both freeze it.
/// * [`advance`](Self::advance) and [`step`](Self::step) move it by hand,
///   whether it is running or not.
///
/// ```
/// use std::time::Duration;
/// use terraphim_clock::{Clock, SyntheticClock};
///
/// let clock = SyntheticClock::paused();
/// clock.advance(Duration::from_secs(90));
/// assert_eq!(clock.now(), Duration::from_secs(90));
/// ```
#[derive(Debug, Clone)]
pub struct SyntheticClock {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    origin: Instant,
    state: Mutex<State>,
    changed: Condvar,
    #[cfg(feature = "tokio")]
    version: tokio::sync::watch::Sender<u64>,
}

#[derive(Debug)]
struct State {
    /// Synthetic time at `anchor`.
    offset: Duration,
    /// Real instant from which running time is counted.
    anchor: Instant,
    scale: f64,
    paused: bool,
    auto_step: Duration,
    next_sleeper: u64,
    /// Identifier and deadline of every caller blocked in a sleep.
    sleepers: Vec<(u64, Duration)>,
}

impl State {
    fn running(&self) -> bool {
        !self.paused && self.scale > 0.0
    }

    fn reading(&self) -> Duration {
        self.reading_at(Instant::now())
    }

    /// The reading at the real instant `now`.
    fn reading_at(&self, now: Instant) -> Duration {
        if !self.running() {
            return self.offset;
        }
        let real = now.saturating_duration_since(self.anchor);
        let scaled =
            Duration::try_from_secs_f64(real.as_secs_f64() * self.scale).unwrap_or(Duration::MAX);
        self.offset.saturating_add(scaled)
    }

    /// Fold the time that has run so far into `offset`, so that a change of
    /// scale or pause state never moves the clock backwards.
    fn re_anchor(&mut self) {
        self.re_anchor_at(Instant::now());
    }

    /// One instant for both, so that no real time is counted twice.
    fn re_anchor_at(&mut self, now: Instant) {
        self.offset = self.reading_at(now);
        self.anchor = now;
    }

    fn pending_sleepers(&self) -> usize {
        let now = self.reading();
        self.sleepers
            .iter()
            .filter(|(_, deadline)| *deadline > now)
            .count()
    }

    fn register_sleeper(&mut self, duration: Duration) -> (u64, Duration) {
        let sleeper = (self.next_sleeper, self.reading().saturating_add(duration));
        self.next_sleeper += 1;
        self.sleepers.push(sleeper);
        sleeper
    }

    fn remove_sleeper(&mut self, id: u64) {
        self.sleepers.retain(|(other, _)| *other != id);
    }

    /// Real time still to wait for `deadline`: `None` once it is reached,
    /// `Some(None)` while the clock is frozen.
    fn real_wait(&self, deadline: Duration) -> Option<Option<Duration>> {
        let now = self.reading();
        if now >= deadline {
            return None;
        }
        if !self.running() {
            return Some(None);
        }
        let real = Duration::try_from_secs_f64((deadline - now).as_secs_f64() / self.scale)
            .unwrap_or(MAX_REAL_WAIT);
        Some(Some(real.clamp(Duration::from_nanos(1), MAX_REAL_WAIT)))
    }
}

impl SyntheticClock {
    /// A running clock at real speed, reading zero.
    #[must_use]
    pub fn new() -> Self {
        Self::build(1.0, false)
    }

    /// A frozen clock reading zero: it moves only when the test moves it.
    #[must_use]
    pub fn paused() -> Self {
        Self::build(1.0, true)
    }

    /// A running clock at `scale` times real speed.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidScale`] if `scale` is negative or not finite.
    pub fn with_scale(scale: f64) -> Result<Self, InvalidScale> {
        Ok(Self::build(checked_scale(scale)?, false))
    }

    fn build(scale: f64, paused: bool) -> Self {
        let origin = Instant::now();
        Self {
            shared: Arc::new(Shared {
                origin,
                state: Mutex::new(State {
                    offset: Duration::ZERO,
                    anchor: origin,
                    scale,
                    paused,
                    auto_step: Duration::ZERO,
                    next_sleeper: 0,
                    sleepers: Vec::new(),
                }),
                changed: Condvar::new(),
                #[cfg(feature = "tokio")]
                version: tokio::sync::watch::Sender::new(0),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every update leaves the state consistent, so a poisoned lock (a test
        // that panicked while holding it) is still safe to read.
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn announce(&self) {
        self.shared.changed.notify_all();
        #[cfg(feature = "tokio")]
        self.shared
            .version
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        {
            let mut state = self.lock();
            state.re_anchor();
            change(&mut state);
        }
        self.announce();
    }

    /// Change how fast the clock runs relative to real time.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidScale`] if `scale` is negative or not finite; the clock
    /// is left unchanged.
    pub fn set_scale(&self, scale: f64) -> Result<(), InvalidScale> {
        let scale = checked_scale(scale)?;
        self.update(|state| state.scale = scale);
        Ok(())
    }

    /// The configured scale. A paused clock keeps its scale for `resume`.
    #[must_use]
    pub fn scale(&self) -> f64 {
        self.lock().scale
    }

    /// Freeze the clock.
    pub fn pause(&self) {
        self.update(|state| state.paused = true);
    }

    /// Let the clock run again. A scale of zero becomes `1.0`.
    pub fn resume(&self) {
        self.update(|state| {
            state.paused = false;
            if state.scale <= 0.0 {
                state.scale = 1.0;
            }
        });
    }

    /// Whether the clock is frozen, by `pause` or by a zero scale.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        !self.lock().running()
    }

    /// Jump forward by `duration`, waking sleepers whose deadline is reached.
    /// The clock keeps running or stays frozen as before.
    pub fn advance(&self, duration: Duration) {
        self.update(|state| state.offset = state.offset.saturating_add(duration));
    }

    /// Frame-step: pause, then advance by `duration`.
    pub fn step(&self, duration: Duration) {
        self.update(|state| {
            state.paused = true;
            state.offset = state.offset.saturating_add(duration);
        });
    }

    /// Make every later [`Clock::now`] reading advance the clock by `tick`
    /// after it is taken; zero turns this off. This is how a time-budgeted loop
    /// is made deterministic, as with `std.sys.Clock.Test.set_step` in Blood.
    pub fn set_auto_step(&self, tick: Duration) {
        self.update(|state| state.auto_step = tick);
    }

    /// The current time, without applying the automatic step.
    #[must_use]
    pub fn reading(&self) -> Duration {
        self.lock().reading()
    }

    /// Block until at least `count` sleepers are waiting for a time the clock
    /// has not reached. Call this before [`advance`](Self::advance) when the
    /// sleeper is on another thread. Returns `false` if `guard` (real time)
    /// expires first.
    #[must_use]
    pub fn wait_for_sleepers(&self, count: usize, guard: Duration) -> bool {
        let state = self.lock();
        let (state, _) = self
            .shared
            .changed
            .wait_timeout_while(state, guard, |state| state.pending_sleepers() < count)
            .unwrap_or_else(PoisonError::into_inner);
        state.pending_sleepers() >= count
    }
}

impl Default for SyntheticClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SyntheticClock {
    fn origin(&self) -> Instant {
        self.shared.origin
    }

    fn now(&self) -> Duration {
        let (reading, stepped) = {
            let mut state = self.lock();
            let reading = state.reading();
            let tick = state.auto_step;
            if !tick.is_zero() {
                state.offset = state.offset.saturating_add(tick);
            }
            (reading, !tick.is_zero())
        };
        if stepped {
            self.announce();
        }
        reading
    }

    fn sleep(&self, duration: Duration) {
        let mut state = self.lock();
        let (id, deadline) = state.register_sleeper(duration);
        // Neither the condition variable nor the watch channel takes the
        // state lock, so announcing while it is held cannot deadlock.
        self.announce();
        while let Some(wait) = state.real_wait(deadline) {
            state = match wait {
                Some(real) => {
                    self.shared
                        .changed
                        .wait_timeout(state, real)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
        state.remove_sleeper(id);
        drop(state);
        self.announce();
    }
}

#[cfg(feature = "tokio")]
mod tokio_support {
    use std::time::Duration;

    use super::SyntheticClock;
    use crate::AsyncClock;

    /// Removes a sleeper even if its future is dropped before completing.
    struct Registration<'a> {
        clock: &'a SyntheticClock,
        id: u64,
    }

    impl Drop for Registration<'_> {
        fn drop(&mut self) {
            self.clock.lock().remove_sleeper(self.id);
            self.clock.announce();
        }
    }

    impl AsyncClock for SyntheticClock {
        async fn sleep_async(&self, duration: Duration) {
            let mut changes = self.shared.version.subscribe();
            let (id, deadline) = self.lock().register_sleeper(duration);
            let _registration = Registration { clock: self, id };
            self.announce();
            loop {
                changes.borrow_and_update();
                let Some(wait) = self.lock().real_wait(deadline) else {
                    break;
                };
                // The sender lives as long as `self`, so `changed` cannot fail.
                match wait {
                    Some(real) => tokio::select! {
                        () = tokio::time::sleep(real) => {}
                        _ = changes.changed() => {}
                    },
                    None => {
                        let _ = changes.changed().await;
                    }
                }
            }
        }
    }

    impl SyntheticClock {
        /// Async form of [`wait_for_sleepers`](Self::wait_for_sleepers). It
        /// yields to the runtime, so sleepers on a current-thread runtime can
        /// register. Guard it with the test harness's own bound.
        pub async fn sleepers_registered(&self, count: usize) {
            let mut changes = self.shared.version.subscribe();
            while {
                changes.borrow_and_update();
                self.lock().pending_sleepers() < count
            } {
                let _ = changes.changed().await;
            }
        }
    }
}

#[cfg(feature = "tokio-test-util")]
impl SyntheticClock {
    /// Freeze this clock and tokio's clock together.
    ///
    /// # Panics
    ///
    /// As `tokio::time::pause`: outside a current-thread runtime, or if tokio
    /// time is already paused (then call [`pause`](Self::pause) instead).
    pub fn pause_with_tokio(&self) {
        self.pause();
        tokio::time::pause();
    }

    /// Advance this clock and tokio's paused clock by the same amount, so that
    /// `tokio::time` timers and this clock's sleepers fire in step.
    ///
    /// # Panics
    ///
    /// As `tokio::time::advance`: if tokio time is not paused.
    pub async fn advance_with_tokio(&self, duration: Duration) {
        self.advance(duration);
        tokio::time::advance(duration).await;
    }
}

#[cfg(test)]
mod tests;
