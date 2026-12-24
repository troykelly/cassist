// SPDX-License-Identifier: Apache-2.0
//! The one local time of the engine.
//!
//! Everything that says when a frame is heard uses this. It is `CLOCK_MONOTONIC_RAW`, because
//! time services bend `CLOCK_MONOTONIC`, by up to 10 % while they correct the time of day. The
//! sound would speed up and slow down with it. `Instant` is that bent clock, so it is not used
//! where the sound is.
//!
//! All processes on one computer see the same numbers. They are of no use after a restart of
//! the computer, and stand still while it sleeps.

use super::Moment;
use nix::time::{clock_gettime, ClockId};
use std::time::Duration;

/// Nanoseconds since some moment before the engine began.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawTime(u64);

fn read(clock: ClockId) -> u64 {
    // Fails only for a clock that the kernel does not have, or if a limit on system calls
    // forbids it. Then nothing here can work, and it shows at the first call.
    let time = clock_gettime(clock).expect("the clocks of Linux can be read");
    Duration::from(time).as_nanos() as u64
}

impl RawTime {
    pub fn now() -> Self {
        Self(read(ClockId::CLOCK_MONOTONIC_RAW))
    }

    pub const fn from_ns(ns: u64) -> Self {
        Self(ns)
    }

    pub const fn ns(self) -> u64 {
        self.0
    }

    pub const fn after(self, ns: u64) -> Self {
        Self(self.0.saturating_add(ns))
    }

    /// 0 if the other one is later.
    pub const fn since(self, earlier: Self) -> u64 {
        self.0.saturating_sub(earlier.0)
    }

    /// Nanoseconds until then, or 0.
    pub fn left(self) -> u64 {
        self.since(Self::now())
    }

    /// Waits until then. Linux cannot sleep on this clock, so it sleeps for the time that is
    /// left, and looks again. While the other clock is bent, one sleep can take a tenth longer:
    /// with at most nine times `late_ns` at once, that is no more than `late_ns`. The system
    /// itself can wake this later still, as always.
    pub fn wait(self, late_ns: u64) {
        loop {
            let left = self.left();
            if left == 0 {
                return;
            }
            let most = late_ns.saturating_mul(9).max(100_000);
            std::thread::sleep(Duration::from_nanos(left.min(most)));
        }
    }

    /// The same moment for a time of `CLOCK_MONOTONIC`, as JACK, ALSA and WebRTC give it. Only
    /// for one that was just read: a second away, it can be wrong by a tenth of a second.
    pub fn of_monotonic(ns: u64) -> Moment {
        let before = Self::now();
        let monotonic = read(ClockId::CLOCK_MONOTONIC);
        let gap = Self::now().since(before);
        let here = before.0 + gap / 2;
        // How far away it lies, a tenth of that for a bent clock, and how exact this was read.
        let away = monotonic.abs_diff(ns);
        Moment {
            ns: (here + ns).saturating_sub(monotonic),
            error_ns: away / 10 + gap / 2 + 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn it_runs_forward_and_waits_long_enough() {
        let mut last = RawTime::now();
        for _ in 0..10_000 {
            let now = RawTime::now();
            assert!(now >= last);
            last = now;
        }
        for (wait, late) in [
            (0, 0),
            (3_000_000, 0),
            (3_000_000, 100_000),
            (20_000_000, u64::MAX),
        ] {
            let begin = RawTime::now();
            begin.after(wait).wait(late);
            assert!(RawTime::now().since(begin) >= wait);
        }
        assert_eq!(last.since(last.after(5)), 0);
        assert_eq!(RawTime::from_ns(7).after(u64::MAX).ns(), u64::MAX);
        assert_eq!(last.left(), 0);
    }

    #[test]
    fn a_time_of_the_other_clock_becomes_the_same_moment() {
        for away in [0, 1_000_000] {
            let before = RawTime::now().ns();
            let monotonic = read(ClockId::CLOCK_MONOTONIC);
            let after = RawTime::now().ns();
            for (time, sign) in [(monotonic + away, 1), (monotonic - away, -1)] {
                let here = RawTime::of_monotonic(time);
                let shift = |ns: u64| ns as i64 + sign * away as i64;
                let error = here.error_ns as i64;
                assert!(here.ns as i64 + error >= shift(before));
                assert!(here.ns as i64 - error <= shift(after));
            }
        }
    }

    /// Where the sound is. Whoever moves more to this clock adds it here.
    const WITHOUT_INSTANT: &[&str] = &["io.rs", "io"];

    #[test]
    fn the_sound_path_does_not_use_the_bent_clock() {
        fn look(path: &Path, found: &mut Vec<String>) {
            if path.is_dir() {
                for entry in std::fs::read_dir(path).unwrap() {
                    look(&entry.unwrap().path(), found);
                }
            } else if path.extension().is_some_and(|end| end == "rs") && !path.ends_with("tests.rs")
            {
                let text = std::fs::read_to_string(path).unwrap();
                // Tests may use it.
                let text = text.split("#[cfg(test)]\nmod tests").next().unwrap();
                let code = text.lines().map(|line| line.split("//").next().unwrap());
                if code.into_iter().any(|line| line.contains("Instant")) {
                    found.push(path.display().to_string());
                }
            }
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        for path in WITHOUT_INSTANT {
            assert!(source.join(path).exists(), "{path}");
            look(&source.join(path), &mut found);
        }
        assert_eq!(found, Vec::<String>::new());
    }
}
