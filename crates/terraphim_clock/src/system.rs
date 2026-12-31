use std::time::{Duration, Instant};

use crate::Clock;

/// Real time: the production default.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    /// A clock whose origin is now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn origin(&self) -> Instant {
        self.origin
    }

    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[cfg(feature = "tokio")]
impl crate::AsyncClock for SystemClock {
    async fn sleep_async(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}
