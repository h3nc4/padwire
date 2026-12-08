//! Monotonic time behind a [`Clock`], so tests drive every timing rule with
//! [`FakeClock`] instead of sleeping.

use std::ops::{Add, AddAssign, Sub};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// A point on a monotonic clock, in whole microseconds since the clock started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(u64);

impl Instant {
    pub const ZERO: Self = Self(0);

    #[must_use]
    pub const fn from_micros(micros: u64) -> Self {
        Self(micros)
    }

    #[must_use]
    pub const fn as_micros(self) -> u64 {
        self.0
    }

    /// The low 32 bits, which is what the wire's wrapping sender time carries.
    #[must_use]
    pub const fn wire_micros(self) -> u32 {
        self.0 as u32
    }

    /// Time from `earlier` to `self`, or zero when `earlier` is later.
    #[must_use]
    pub fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_micros(self.0.saturating_sub(earlier.0))
    }

    #[must_use]
    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        self.0.checked_add(micros(duration)).map(Self)
    }
}

impl Add<Duration> for Instant {
    type Output = Self;

    /// Saturates at the end of time rather than wrapping.
    fn add(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(micros(duration)))
    }
}

impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, duration: Duration) {
        *self = *self + duration;
    }
}

impl Sub for Instant {
    type Output = Duration;

    fn sub(self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }
}

/// Whole microseconds in `duration`, truncating anything finer.
fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// A source of monotonic time.
pub trait Clock {
    fn now(&self) -> Instant;
}

impl<C: Clock + ?Sized> Clock for &C {
    fn now(&self) -> Instant {
        (**self).now()
    }
}

impl<C: Clock + ?Sized> Clock for Box<C> {
    fn now(&self) -> Instant {
        (**self).now()
    }
}

impl<C: Clock + ?Sized> Clock for Arc<C> {
    fn now(&self) -> Instant {
        (**self).now()
    }
}

/// The operating system's monotonic clock, starting at [`Instant::ZERO`] when created.
#[derive(Clone, Copy, Debug)]
pub struct SystemClock {
    origin: std::time::Instant,
}

impl SystemClock {
    #[must_use]
    pub fn new() -> Self {
        Self {
            origin: std::time::Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant(micros(self.origin.elapsed()))
    }
}

/// A clock that moves only when told to. Clones share one time, so a test
/// keeps a clone and advances the clock the code under test reads.
#[derive(Clone, Debug, Default)]
pub struct FakeClock {
    micros: Arc<AtomicU64>,
}

impl FakeClock {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn starting_at(start: Instant) -> Self {
        Self {
            micros: Arc::new(AtomicU64::new(start.0)),
        }
    }

    /// Moves the clock forward by `by`, truncated to whole microseconds.
    pub fn advance(&self, by: Duration) {
        let by = micros(by);
        let _ = self
            .micros
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |now| {
                Some(now.saturating_add(by))
            });
    }

    /// Moves the clock to `to`, and panics when `to` is earlier than now.
    pub fn set(&self, to: Instant) {
        let before = self.micros.fetch_max(to.0, Ordering::SeqCst);
        assert!(
            before <= to.0,
            "FakeClock moved back from {before} us to {} us",
            to.0
        );
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        Instant(self.micros.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_clock_moves_by_exact_amounts() {
        let clock = FakeClock::new();
        assert_eq!(clock.now(), Instant::ZERO);
        clock.advance(Duration::from_millis(4));
        assert_eq!(clock.now(), Instant::from_micros(4_000));
        clock.advance(Duration::from_micros(1));
        assert_eq!(clock.now().as_micros(), 4_001);
    }

    #[test]
    fn fake_clock_clones_share_time() {
        let clock = FakeClock::starting_at(Instant::from_micros(10));
        let reader: Box<dyn Clock> = Box::new(clock.clone());
        clock.advance(Duration::from_millis(500));
        assert_eq!(reader.now(), Instant::from_micros(500_010));
        clock.set(Instant::from_micros(30_000_000));
        assert_eq!(reader.now() - Instant::ZERO, Duration::from_secs(30));
    }

    #[test]
    #[should_panic(expected = "moved back")]
    fn fake_clock_refuses_to_go_back() {
        let clock = FakeClock::starting_at(Instant::from_micros(5));
        clock.set(Instant::from_micros(4));
    }

    #[test]
    fn advance_truncates_below_a_microsecond() {
        let clock = FakeClock::new();
        clock.advance(Duration::from_nanos(1_999));
        assert_eq!(clock.now().as_micros(), 1);
    }

    #[test]
    fn arithmetic_saturates() {
        let late = Instant::from_micros(u64::MAX - 1);
        assert_eq!(
            late + Duration::from_secs(1),
            Instant::from_micros(u64::MAX)
        );
        assert_eq!(late.checked_add(Duration::from_secs(1)), None);
        assert_eq!(Instant::ZERO - late, Duration::ZERO);
        let mut t = Instant::ZERO;
        t += Duration::from_millis(20);
        assert_eq!(
            t.saturating_duration_since(Instant::from_micros(5_000)),
            Duration::from_millis(15)
        );
    }

    #[test]
    fn wire_micros_wraps_at_32_bits() {
        let t = Instant::from_micros(u64::from(u32::MAX) + 3);
        assert_eq!(t.wire_micros(), 2);
        assert_eq!(Instant::from_micros(7).wire_micros(), 7);
    }

    #[test]
    fn system_clock_never_goes_back() {
        let clock = SystemClock::new();
        let first = clock.now();
        assert!(clock.now() >= first);
    }
}
