//! A runtime's monotonic clock. Hosts give `performance.now()` its origin, so script time and
//! timer deadlines agree, and a test can stand in its own clock wherever one is read.
use std::time::{Duration, Instant};

/// A point on a runtime's monotonic clock: nanoseconds since the runtime started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonotonicTime(u64);

impl MonotonicTime {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(u64::MAX);

    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }

    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    /// Milliseconds since the origin, as `performance.now()` reports them; negative and NaN
    /// read as the origin.
    pub fn from_millis_f64(ms: f64) -> Self {
        Self((ms.max(0.0) * 1e6) as u64)
    }

    pub fn as_millis_f64(self) -> f64 {
        self.0 as f64 / 1e6
    }

    pub fn saturating_add(self, by: Duration) -> Self {
        Self(
            self.0
                .saturating_add(u64::try_from(by.as_nanos()).unwrap_or(u64::MAX)),
        )
    }

    pub fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }
}

/// Where a runtime's clock starts.
#[derive(Clone, Copy, Debug)]
pub struct TimeOrigin(Instant);

impl TimeOrigin {
    pub fn now() -> Self {
        Self(Instant::now())
    }

    /// The time on this clock at `instant`; before the origin reads as the origin.
    pub fn at(&self, instant: Instant) -> MonotonicTime {
        let nanos = instant.saturating_duration_since(self.0).as_nanos();
        MonotonicTime(u64::try_from(nanos).unwrap_or(u64::MAX))
    }

    pub fn elapsed(&self) -> MonotonicTime {
        self.at(Instant::now())
    }

    /// The instant a time on this clock stands for, to sleep until it.
    pub fn instant(&self, time: MonotonicTime) -> Instant {
        let by = Duration::from_nanos(time.0);
        // A time past what `Instant` holds stands for the far future.
        self.0
            .checked_add(by)
            .unwrap_or_else(|| self.0 + Duration::from_secs(100 * 365 * 24 * 3600))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millis_round_trip_and_clamp_below_the_origin() {
        assert_eq!(MonotonicTime::from_millis_f64(1.5).as_nanos(), 1_500_000);
        assert_eq!(MonotonicTime::from_millis_f64(-3.0), MonotonicTime::ZERO);
        assert_eq!(
            MonotonicTime::from_millis_f64(f64::NAN),
            MonotonicTime::ZERO
        );
        assert_eq!(MonotonicTime::from_nanos(2_500_000).as_millis_f64(), 2.5);
        assert_eq!(
            MonotonicTime::MAX.saturating_add(Duration::from_secs(1)),
            MonotonicTime::MAX
        );
    }

    #[test]
    fn an_origin_maps_instants_both_ways() {
        let origin = TimeOrigin::now();
        let later = origin.instant(MonotonicTime::from_nanos(5_000));
        assert_eq!(origin.at(later), MonotonicTime::from_nanos(5_000));
        assert!(origin.elapsed() >= MonotonicTime::ZERO);
    }
}
