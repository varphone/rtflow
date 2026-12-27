//! Time-source abstraction for runtime components.
//!
//! The default [`SystemClock`] delegates to the OS monotonic/wall clocks, so
//! production behavior is unchanged. [`ManualClock`] exists for deterministic
//! tests: its monotonic reading only moves when advanced. Adoption is gradual
//! (currently `TaskSupervisor::shutdown_after`); hot media paths keep concrete
//! `tokio`/`std` instants until profiling shows a need, so this trait adds no
//! per-packet overhead anywhere.

use std::sync::Mutex;
use std::time::{Duration, SystemTime};
use tokio::time::Instant;

/// A source of monotonic (`now`) and wall-clock (`wall_now`) readings.
pub trait Clock: Send + Sync {
    /// Current monotonic instant.
    fn now(&self) -> Instant;
    /// Current wall-clock time (defaults to the OS system time).
    fn wall_now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Production clock backed by the OS monotonic and wall clocks.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Deterministic clock for tests: `now()` returns the stored instant and
/// only moves via [`ManualClock::advance`] / [`ManualClock::set`]. The wall
/// clock still reports real time (deterministic tests assert on monotonic
/// durations, not wall timestamps).
#[derive(Debug)]
pub struct ManualClock {
    now: Mutex<Instant>,
}

impl ManualClock {
    /// Create a manual clock parked at `start`.
    pub fn new(start: Instant) -> Self {
        Self {
            now: Mutex::new(start),
        }
    }

    /// Move the monotonic reading forward by `duration`.
    pub fn advance(&self, duration: Duration) {
        let mut now = self
            .now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(advanced) = now.checked_add(duration) {
            *now = advanced;
        }
    }

    /// Set the monotonic reading to `instant`.
    pub fn set(&self, instant: Instant) {
        *self
            .now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = instant;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *self
            .now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_only_moves_when_advanced() {
        let start = Instant::now();
        let clock = ManualClock::new(start);
        assert_eq!(clock.now(), start);
        clock.advance(Duration::from_secs(5));
        assert_eq!(clock.now(), start + Duration::from_secs(5));
        clock.set(start);
        assert_eq!(clock.now(), start);
    }

    #[test]
    fn system_clock_is_monotonic() {
        let clock = SystemClock;
        let first = clock.now();
        let second = clock.now();
        assert!(second >= first);
        assert!(clock.wall_now() >= SystemTime::now() - Duration::from_secs(1));
    }
}
