// SPDX-License-Identifier: Apache-2.0
//! str0m and tokio know only `Instant`, a clock that time services bend. The sound has the raw
//! one of the engine. Both are read together here, each time anew: a pair that is kept goes
//! wrong while one of them is bent.

use crate::io::{Moment, RawTime};
use std::time::{Duration, Instant};

/// A sleep on the bent clock can last a tenth longer. What may be late by so much, 2.5 ms, is
/// waited for at once.
const NEAR_NS: u64 = 22_500_000;

#[derive(Clone, Copy, Debug)]
pub(super) struct Now {
    pub raw: RawTime,
    pub library: Instant,
    /// How exactly the two belong together.
    error_ns: u64,
}

impl Now {
    pub fn read() -> Self {
        let before = RawTime::now();
        let library = Instant::now();
        let gap = RawTime::now().since(before);
        Self {
            raw: before.after(gap / 2),
            library,
            error_ns: gap / 2 + 1,
        }
    }

    /// When something was, that the library saw a short while ago.
    pub fn moment(&self, seen: Instant) -> Moment {
        let age = self.library.saturating_duration_since(seen).as_nanos() as u64;
        Moment {
            at: RawTime::from_ns(self.raw.ns().saturating_sub(age)),
            error_ns: age / 8 + self.error_ns,
        }
    }

    /// For the library, the same moment a short while ago or ahead.
    pub fn library_time(&self, at: RawTime) -> Instant {
        let ago = Duration::from_nanos(self.raw.since(at));
        let ahead = Duration::from_nanos(at.since(self.raw));
        self.library.checked_sub(ago).unwrap_or(self.library) + ahead
    }

    /// When to look again whether `at` has come.
    pub fn wake(&self, at: RawTime) -> Instant {
        let left = at.since(self.raw);
        let nap = if left > NEAR_NS {
            (left / 9 * 8).max(NEAR_NS)
        } else {
            left
        };
        self.library + Duration::from_nanos(nap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_one_clock_into_the_other() {
        for _ in 0..100 {
            let before = RawTime::now();
            let seen = Instant::now();
            let after = RawTime::now();
            std::thread::sleep(Duration::from_micros(100));
            let now = Now::read();
            let moment = now.moment(seen);
            assert!(moment.at.ns() + moment.error_ns >= before.ns());
            assert!(moment.at.ns() <= after.ns() + moment.error_ns);
            // And back.
            let back = now.library_time(moment.at);
            assert!(back.max(seen) - back.min(seen) <= Duration::from_nanos(1));
        }
    }

    /// Bent by a tenth, no sleep is more than 2.5 ms late, and there are few of them.
    #[test]
    fn is_never_much_too_late() {
        let now = Now::read();
        for wait in [0, 1_000, 20_000_000, 40_000_000, 1_000_000_000] {
            let mut left = wait;
            let mut naps = 0;
            while left > 0 {
                let ahead = Now { ..now }.wake(now.raw.after(left)) - now.library;
                let lasts = ahead.as_nanos() as u64 * 1_000 / 899;
                assert!(lasts <= left + 2_600_000, "{left}");
                left = left.saturating_sub(lasts);
                naps += 1;
            }
            assert!(naps <= 2 + wait / 100_000_000, "{wait}: {naps}");
        }
    }
}
