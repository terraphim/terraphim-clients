//! Injectable time.
//!
//! Code that needs time takes a [`Clock`] instead of calling `Instant::now` or
//! `thread::sleep`. Production passes [`SystemClock`]; tests pass a
//! [`SyntheticClock`], which behaves like the clock of a real-time game: it can
//! run faster or slower than real time, be paused, resumed, and stepped by hand.
//!
//! Waiting for something to happen is not a use for this crate. Wait for the
//! event itself (a channel, a readiness probe, process exit); see
//! `docs/engineering/synthetic-time-testing.md`.

#![forbid(unsafe_code)]

mod synthetic;
mod system;

pub use synthetic::{InvalidScale, SyntheticClock};
pub use system::SystemClock;

use std::time::{Duration, Instant};

/// Furthest offset [`Clock::now_instant`] represents: about a century, which
/// every platform's `Instant` can hold.
const INSTANT_CAP: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// A monotonic clock that code under test can be handed.
pub trait Clock: std::fmt::Debug + Send + Sync {
    /// The instant at which this clock read zero.
    fn origin(&self) -> Instant;

    /// Time on this clock since its origin.
    fn now(&self) -> Duration;

    /// Block the calling thread until `duration` has passed on this clock.
    fn sleep(&self, duration: Duration);

    /// [`Clock::now`] in nanoseconds, saturating at `u64::MAX`.
    fn now_nanos(&self) -> u64 {
        u64::try_from(self.now().as_nanos()).unwrap_or(u64::MAX)
    }

    /// [`Clock::now`] as an [`Instant`], saturating about a century after the
    /// origin so that it never goes backwards.
    fn now_instant(&self) -> Instant {
        let origin = self.origin();
        origin
            .checked_add(self.now().min(INSTANT_CAP))
            .unwrap_or(origin)
    }

    /// Time on this clock since `earlier`, which must come from
    /// [`Clock::now_instant`] on the same clock. Zero if `earlier` is later.
    fn elapsed(&self, earlier: Instant) -> Duration {
        self.now_instant().saturating_duration_since(earlier)
    }
}

/// Async sleeping on a [`Clock`].
#[cfg(feature = "tokio")]
pub trait AsyncClock: Clock {
    /// Complete once `duration` has passed on this clock.
    fn sleep_async(&self, duration: Duration) -> impl std::future::Future<Output = ()> + Send;
}
