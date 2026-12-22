// SPDX-License-Identifier: Apache-2.0
//! Where playback should be by now, for whoever extrapolates the position.

use super::linux::SAMPLE_RATE;
use std::time::{Duration, Instant};

/// A position and when it held. While playing, the position should move on from
/// here in real time. Nothing is remembered besides, so waits that add up, a
/// clock that drifts and lost time that is caught up need no care of their own.
#[derive(Clone, Copy)]
pub(super) struct Anchor {
    pub(super) at: Instant,
    pub(super) frame: u64,
}

impl Anchor {
    /// Whether `frame` is further than `limit` from where it should be, either
    /// way. It never lies before the anchor, because a seek sets a new one.
    pub(super) fn is_off(self, now: Instant, frame: u64, limit: Duration) -> bool {
        let moved = frame.saturating_sub(self.frame) * 1_000_000 / u64::from(SAMPLE_RATE);
        let passed = now.saturating_duration_since(self.at);
        passed.abs_diff(Duration::from_micros(moved)) > limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(1);
    const MS: u64 = 48;

    /// Playback on a clock made up here.
    struct Tape {
        anchor: Anchor,
        now: Instant,
        /// Microseconds, so that a slow clock can be expressed.
        played: u64,
        breaks: usize,
    }

    impl Tape {
        fn new() -> Self {
            let now = Instant::now();
            Self {
                anchor: Anchor { at: now, frame: 0 },
                now,
                played: 0,
                breaks: 0,
            }
        }

        fn wait(&mut self, ms: u64) {
            self.now += Duration::from_millis(ms);
        }

        /// Renders `ms` of content within `us` microseconds for each of them.
        fn play(&mut self, ms: u64, us: u64) {
            for _ in 0..ms / 10 {
                self.now += Duration::from_micros(us * 10);
                self.played += 10_000;
                let frame = self.played * MS / 1_000;
                if self.anchor.is_off(self.now, frame, LIMIT) {
                    self.breaks += 1;
                    self.anchor = Anchor {
                        at: self.now,
                        frame,
                    };
                }
            }
        }
    }

    #[test]
    fn only_more_than_the_limit_counts() {
        let anchor = Anchor {
            at: Instant::now(),
            frame: 500 * MS,
        };
        let off = |passed_ms: u64, moved_ms: u64| {
            let now = anchor.at + Duration::from_millis(passed_ms);
            anchor.is_off(now, (500 + moved_ms) * MS, LIMIT)
        };
        assert!(!off(0, 0));
        assert!(!off(1_000, 0));
        assert!(off(1_001, 0));
        assert!(!off(0, 1_000));
        assert!(off(0, 1_001));
        assert!(!off(100_000, 99_000));
        // Seven days in, without overflow.
        let week = 7 * 24 * 3_600_000;
        assert!(!off(week, week - 1_000));
        assert!(off(week, week + 1_001));
    }

    #[test]
    fn short_waits_add_up() {
        let mut tape = Tape::new();
        let mut counts = Vec::new();
        for _ in 0..10 {
            tape.play(500, 1_000);
            tape.wait(900);
            tape.play(10, 1_000);
            counts.push(tape.breaks);
        }
        assert_eq!(counts, [0, 1, 1, 2, 2, 3, 3, 4, 4, 5]);
    }

    #[test]
    fn a_long_wait_counts_once_when_content_returns() {
        let mut tape = Tape::new();
        tape.wait(14_000);
        assert_eq!(tape.breaks, 0);
        tape.play(60_000, 1_000);
        assert_eq!(tape.breaks, 1);
    }

    #[test]
    fn what_is_caught_up_does_not_count() {
        let mut tape = Tape::new();
        for _ in 0..10 {
            tape.wait(900);
            // Twice as fast, until the 900 ms are made good.
            tape.play(1_800, 500);
            tape.play(5_000, 1_000);
        }
        assert_eq!(tape.breaks, 0);
    }

    #[test]
    fn drift_counts_each_time_it_reaches_the_limit() {
        // 1% slow and 1% fast: the limit is reached about every 100 seconds.
        for us in [1_010, 990] {
            let mut tape = Tape::new();
            tape.play(99_000, us);
            assert_eq!(tape.breaks, 0, "{us}");
            tape.play(3_000, us);
            assert_eq!(tape.breaks, 1, "{us}");
            tape.play(150_000, us);
            assert_eq!(tape.breaks, 2, "{us}");
        }
        // An output that does not pace, at twice real time.
        let mut tape = Tape::new();
        tape.play(20_000, 500);
        assert!((9..=10).contains(&tape.breaks), "{}", tape.breaks);
    }
}
