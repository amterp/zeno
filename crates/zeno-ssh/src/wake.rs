//! Detects system sleep and wake by comparing two monotonic clocks.
//!
//! One clock keeps ticking while the machine is asleep and the other pauses. While the machine
//! stays awake both advance at the same rate; after a lid close or suspend, their difference
//! grows by the duration of the sleep.

use std::time::Duration;

/// Readings from a sleep-inclusive clock and an awake-only clock at the same moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockReading {
    pub including_sleep: Duration,
    pub awake: Duration,
}

/// The machine's sleep-aware and awake-only monotonic clocks. A trait, so a test can close a
/// lid without sleeping.
pub trait SleepClock: Send + Sync {
    fn read(&self) -> Option<ClockReading>;
}

/// The clocks of the machine this runs on.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock;

impl SleepClock for SystemClock {
    fn read(&self) -> Option<ClockReading> {
        read_system_clocks()
    }
}

/// Tracks clock readings across polls and reports how long the machine slept since the last poll.
#[derive(Debug, Default)]
pub(crate) struct WakeDetector {
    last: Option<ClockReading>,
}

impl WakeDetector {
    /// Minimum divergence between the two clocks before a poll counts as a wake from sleep.
    /// Small scheduling jitter while awake stays well below this; a real lid close is longer.
    pub(crate) const SLEEP_THRESHOLD: Duration = Duration::from_secs(2);

    pub(crate) fn new(clock: &dyn SleepClock) -> WakeDetector {
        WakeDetector { last: clock.read() }
    }

    /// Reads the clocks and returns the sleep duration if the machine woke since the last poll.
    pub(crate) fn poll(&mut self, clock: &dyn SleepClock) -> Option<Duration> {
        let now = clock.read()?;
        let prev = self.last.replace(now)?;
        let total = now.including_sleep.saturating_sub(prev.including_sleep);
        let awake = now.awake.saturating_sub(prev.awake);
        let slept = total.saturating_sub(awake);
        (slept >= Self::SLEEP_THRESHOLD).then_some(slept)
    }
}

/// Maximum gap allowed between the two surrounding `awake` reads when bracketing
/// `including_sleep`, so thread preemption between syscalls cannot look like system sleep.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const MAX_READ_SPAN: Duration = Duration::from_millis(100);

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_system_clocks() -> Option<ClockReading> {
    #[cfg(target_os = "macos")]
    const INCLUDING_SLEEP: libc::clockid_t = libc::CLOCK_MONOTONIC_RAW;
    #[cfg(target_os = "macos")]
    const AWAKE: libc::clockid_t = libc::CLOCK_UPTIME_RAW;

    #[cfg(target_os = "linux")]
    const INCLUDING_SLEEP: libc::clockid_t = libc::CLOCK_BOOTTIME;
    #[cfg(target_os = "linux")]
    const AWAKE: libc::clockid_t = libc::CLOCK_MONOTONIC;

    for _ in 0..3 {
        let before = clock_duration(AWAKE)?;
        let including_sleep = clock_duration(INCLUDING_SLEEP)?;
        let after = clock_duration(AWAKE)?;
        if after.saturating_sub(before) <= MAX_READ_SPAN {
            return Some(ClockReading { including_sleep, awake: before });
        }
    }
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_system_clocks() -> Option<ClockReading> {
    None
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn clock_duration(clock: libc::clockid_t) -> Option<Duration> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `clock_gettime` writes only into `ts`, which is valid for the duration of the call.
    if unsafe { libc::clock_gettime(clock, &raw mut ts) } != 0 {
        return None;
    }
    let secs = u64::try_from(ts.tv_sec).ok()?;
    let nanos = u32::try_from(ts.tv_nsec).ok()?;
    Some(Duration::new(secs, nanos))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use super::{ClockReading, SleepClock, SystemClock, WakeDetector};

    struct FakeClock(Mutex<Option<ClockReading>>);

    impl FakeClock {
        fn new(including_sleep: Duration, awake: Duration) -> FakeClock {
            FakeClock(Mutex::new(Some(ClockReading { including_sleep, awake })))
        }

        fn advance_awake(&self, by: Duration) {
            if let Some(reading) = self.0.lock().unwrap().as_mut() {
                reading.including_sleep += by;
                reading.awake += by;
            }
        }

        fn sleep(&self, by: Duration) {
            if let Some(reading) = self.0.lock().unwrap().as_mut() {
                reading.including_sleep += by;
            }
        }

        fn set(&self, reading: Option<ClockReading>) {
            *self.0.lock().unwrap() = reading;
        }
    }

    impl SleepClock for FakeClock {
        fn read(&self) -> Option<ClockReading> {
            *self.0.lock().unwrap()
        }
    }

    #[test]
    fn awake_ticks_and_sub_threshold_jitter_do_not_report_wake() {
        let clock = FakeClock::new(Duration::from_secs(100), Duration::from_secs(100));
        let mut detector = WakeDetector::new(&clock);

        for _ in 0..10 {
            clock.advance_awake(Duration::from_secs(1));
            assert_eq!(detector.poll(&clock), None);
        }

        // Sub-threshold drift (< 2 s) is ignored.
        clock.sleep(Duration::from_millis(1999));
        assert_eq!(detector.poll(&clock), None);
    }

    #[test]
    fn sleep_at_or_above_threshold_reports_once_per_wake() {
        let clock = FakeClock::new(Duration::from_secs(10), Duration::from_secs(10));
        let mut detector = WakeDetector::new(&clock);

        clock.sleep(Duration::from_secs(45));
        clock.advance_awake(Duration::from_secs(1));
        assert_eq!(detector.poll(&clock), Some(Duration::from_secs(45)));

        // Next awake poll does not repeat the wake.
        clock.advance_awake(Duration::from_secs(1));
        assert_eq!(detector.poll(&clock), None);

        // A second sleep fires again.
        clock.sleep(WakeDetector::SLEEP_THRESHOLD);
        assert_eq!(detector.poll(&clock), Some(WakeDetector::SLEEP_THRESHOLD));
        assert_eq!(detector.poll(&clock), None);
    }

    #[test]
    fn missing_clock_reading_preserves_prior_baseline() {
        let clock = FakeClock::new(Duration::from_secs(10), Duration::from_secs(10));
        let mut detector = WakeDetector::new(&clock);

        clock.set(None);
        assert_eq!(detector.poll(&clock), None);

        clock.set(Some(ClockReading {
            including_sleep: Duration::from_secs(30),
            awake: Duration::from_secs(11),
        }));
        assert_eq!(detector.poll(&clock), Some(Duration::from_secs(19)));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn system_clock_reads_without_spurious_wake() {
        let mut detector = WakeDetector::new(&SystemClock);
        assert!(SystemClock.read().is_some());
        assert_eq!(detector.poll(&SystemClock), None);
    }
}
