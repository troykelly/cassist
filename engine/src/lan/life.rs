// SPDX-License-Identifier: Apache-2.0
//! How much time has passed for the pairings. It only grows, and no clock that somebody can
//! set decides how fast: a wrong one adds at most `CUT`, and only once in each process.
//!
//! It grows by the time awake, by each sleep, and by the time that the player was off. Of each
//! sleep and each time off, at most `CUT` counts.
//!
//! Nothing here waits, reads a clock or a file, or knows of pairings.

use std::time::Duration;

/// So much counts at most of one sleep, or of one time off. Sleeps without a look between them
/// share it: the clocks cannot tell them apart. A running service means to look every second,
/// but a short wake or a busy computer can leave that out.
pub(super) const CUT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// One look at the clocks of the computer.
#[derive(Clone, Copy, Debug)]
pub(super) struct Look {
    /// Since some moment, without the time asleep (CLOCK_MONOTONIC).
    pub awake: Duration,
    /// Since some moment, with the time asleep (CLOCK_BOOTTIME).
    pub running: Duration,
    /// In Unix seconds, and only if it is believed.
    pub clock: Option<u64>,
}

/// What the file keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Kept {
    /// In whole seconds.
    pub passed: u64,
    /// The clock that belongs to it, to find out later how long the player was off. `None` if
    /// no clock was ever believed.
    pub clock: Option<u64>,
}

/// The player was off for longer than what was counted, by the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LongOff {
    /// In Unix seconds, by the clock of then.
    pub since: u64,
}

/// One for the whole process: a service that starts again in it was not off.
#[derive(Debug)]
pub(super) struct Life {
    passed: Duration,
    awake: Duration,
    /// The longest time asleep that a look has shown. The two clocks are not read in the same
    /// moment, so the difference trembles, and only a new highest one is a sleep.
    asleep: Duration,
    /// The clock at a look, and `running` at that look.
    clock: Option<(u64, Duration)>,
    /// Whether the time off before this process was counted.
    is_off_counted: bool,
}

impl Life {
    pub(super) fn start(kept: Kept, look: Look) -> Self {
        Self {
            passed: Duration::from_secs(kept.passed),
            awake: look.awake,
            asleep: look.running.saturating_sub(look.awake),
            clock: kept.clock.map(|clock| (clock, look.running)),
            is_off_counted: false,
        }
    }

    /// The same process has opened the file again. An older copy of it cannot turn time back.
    pub(super) fn reopen(&mut self, kept: Kept) {
        self.passed = self.passed.max(Duration::from_secs(kept.passed));
    }

    /// Call it before anything counts as a use, or a sleep would come after the use.
    pub(super) fn look(&mut self, look: Look) -> Option<LongOff> {
        self.passed += look.awake.saturating_sub(self.awake);
        self.awake = self.awake.max(look.awake);
        let asleep = look.running.saturating_sub(look.awake);
        self.passed += asleep.saturating_sub(self.asleep).min(CUT);
        self.asleep = self.asleep.max(asleep);

        // Without a clock that is believed, the kept one goes on uncut. Otherwise the time
        // since the start would count again as time off.
        let clock = look.clock?;
        let before = self.clock.replace((clock, look.running));
        if std::mem::replace(&mut self.is_off_counted, true) {
            return None;
        }
        let (kept, then) = before?;
        let expected = kept.saturating_add(look.running.saturating_sub(then).as_secs());
        let off = Duration::from_secs(clock.saturating_sub(expected));
        self.passed += off.min(CUT);
        (off > CUT).then_some(LongOff { since: kept })
    }

    pub(super) fn passed(&self) -> u64 {
        self.passed.as_secs()
    }

    /// Whether the clock was believed in this process.
    pub(super) fn is_dated(&self) -> bool {
        self.is_off_counted
    }

    /// For the file, at the moment of the last look.
    pub(super) fn keep(&self) -> Kept {
        let running = self.awake + self.asleep;
        let goes_on = |(clock, then): (u64, Duration)| {
            clock.saturating_add(running.saturating_sub(then).as_secs())
        };
        Kept {
            passed: self.passed(),
            clock: self.clock.map(goes_on),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;
    const WEEK: u64 = 7 * DAY;
    const TODAY: u64 = 1_800_000_000;

    fn look(awake: u64, asleep: u64, clock: Option<u64>) -> Look {
        Look {
            awake: Duration::from_secs(awake),
            running: Duration::from_secs(awake + asleep),
            clock,
        }
    }

    fn kept(passed: u64, clock: u64) -> Kept {
        Kept {
            passed,
            clock: Some(clock),
        }
    }

    #[test]
    fn a_time_off_counts_once_and_up_to_a_week() {
        for (off, counted) in [
            (0, 0),
            (16 * 3_600, 16 * 3_600),
            (WEEK, WEEK),
            (WEEK + 1, WEEK),
            (730 * DAY, WEEK),
        ] {
            let mut life = Life::start(kept(1_000, TODAY), look(50, 0, None));
            assert_eq!(life.look(look(649, 0, None)), None);
            assert_eq!(life.passed(), 1_599);
            let long = life.look(look(650, 0, Some(TODAY + off + 600)));
            assert_eq!(long.is_some(), off > WEEK, "{off}");
            assert_eq!(life.passed(), 1_600 + counted, "{off}");
            // A clock that is believed later, wherever it goes, adds nothing.
            life.look(look(651, 0, Some(TODAY + 9_000 * DAY)));
            assert_eq!(life.passed(), 1_601 + counted);
        }
    }

    #[test]
    fn a_clock_that_went_back_adds_nothing_and_takes_nothing() {
        let mut life = Life::start(kept(5 * DAY, TODAY), look(0, 0, None));
        assert_eq!(life.look(look(600, 0, Some(TODAY - 900 * DAY))), None);
        let now = kept(5 * DAY + 600, TODAY - 900 * DAY);
        assert_eq!(life.keep(), now);
    }

    #[test]
    fn a_clock_that_was_never_set_leaves_the_running_time() {
        let mut life = Life::start(Kept::default(), look(0, 0, None));
        life.look(look(100 * DAY, 0, None));
        let only_ran = Kept {
            passed: 100 * DAY,
            clock: None,
        };
        assert_eq!(life.keep(), only_ran);
        // The first one that is believed tells nothing about the time before.
        assert_eq!(life.look(look(100 * DAY, 0, Some(TODAY))), None);
        assert_eq!(life.keep(), kept(100 * DAY, TODAY));
    }

    #[test]
    fn a_sleep_before_the_first_belief_counts_once() {
        let mut life = Life::start(kept(0, TODAY), look(0, 0, None));
        life.look(look(10, 3 * DAY, None));
        assert_eq!(life.keep(), kept(3 * DAY + 10, TODAY + 3 * DAY + 10));
        let clock = TODAY + 3 * DAY + 600;
        assert_eq!(life.look(look(600, 3 * DAY, Some(clock))), None);
        assert_eq!(life.passed(), 3 * DAY + 600);
        // Also one that is longer than what counts of it.
        let mut life = Life::start(kept(0, TODAY), look(0, 0, None));
        life.look(look(10, 30 * DAY, None));
        let clock = TODAY + 30 * DAY + 600;
        assert_eq!(life.look(look(600, 30 * DAY, Some(clock))), None);
        assert_eq!(life.passed(), WEEK + 600);
    }

    #[test]
    fn each_sleep_is_cut_by_itself() {
        let mut life = Life::start(Kept::default(), look(0, 0, None));
        life.look(look(1, 30 * DAY, None));
        assert_eq!(life.passed(), WEEK + 1);
        life.look(look(2, 395 * DAY, None));
        assert_eq!(life.passed(), 2 * WEEK + 2);
        life.look(look(3, 396 * DAY, None));
        assert_eq!(life.passed(), 2 * WEEK + DAY + 3);
    }

    /// If nobody looked in between, for whatever reason.
    #[test]
    fn sleeps_between_two_looks_count_as_one() {
        let mut life = Life::start(Kept::default(), look(0, 0, None));
        // Four days, awake for a minute, and four days.
        life.look(look(60, 8 * DAY, None));
        assert_eq!(life.passed(), WEEK + 60);
        life.look(look(120, 12 * DAY, None));
        assert_eq!(life.passed(), WEEK + 4 * DAY + 120);
    }

    /// The two clocks are read one after the other, with some time between them each time.
    #[test]
    fn a_million_looks_add_no_time() {
        let mut life = Life::start(Kept::default(), look(0, 0, None));
        for number in 1..=1_000_000_u64 {
            let awake = Duration::from_micros(number * 100);
            life.look(Look {
                awake,
                running: awake + Duration::from_micros(number % 90),
                clock: None,
            });
        }
        assert_eq!(life.passed(), 100);
    }

    #[test]
    fn the_same_process_was_never_off() {
        let mut life = Life::start(kept(0, TODAY), look(0, 0, None));
        life.look(look(600, 0, Some(TODAY + 600)));
        let saved = life.keep();
        life.look(look(900, 0, None));
        life.reopen(saved);
        life.look(look(1_000, 0, Some(TODAY + 50 * DAY)));
        assert_eq!(life.passed(), 1_000);
    }

    /// Thousands of ways, against a plain list of what happened.
    #[test]
    fn whatever_the_clock_does_the_sum_is_the_plain_one() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let sizes = [1, 599, 3_600, DAY, WEEK - 1, WEEK, WEEK + 1, 400 * DAY];
        let (mut offs, mut sleeps, mut cuts) = (0, 0, 0);
        for _ in 0..5_000 {
            // The real time, how wrong the clock is, and what a plain list says has passed.
            let (mut real, mut wrong) = (TODAY, 0_i64);
            let mut plain = 0_u64;
            let shown = |real: u64, wrong: i64| real.saturating_add_signed(wrong);
            let (mut awake, mut asleep) = (0, 0);
            let mut life = Life::start(Kept::default(), look(0, 0, None));
            // What the clock said when it was last believed, and the running time since.
            let mut model: Option<u64> = None;
            let mut is_counted = false;
            let mut disk = (life.keep(), plain, model);
            for _ in 0..40 {
                let size = sizes[random(8) as usize];
                let mut believed = false;
                match random(8) {
                    0 | 1 => {
                        (real, awake) = (real + size, awake + size);
                        plain += size;
                        model = model.map(|clock| clock + size);
                    }
                    2 => {
                        (real, asleep) = (real + size, asleep + size);
                        plain += size.min(WEEK);
                        model = model.map(|clock| clock + size);
                        sleeps += 1;
                    }
                    3 => {
                        let by = i64::try_from(size).unwrap();
                        wrong = [0, by, -by][random(3) as usize];
                    }
                    4 | 5 => believed = true,
                    6 => disk = (life.keep(), plain, model),
                    // Off, or a power cut if nothing was saved just before.
                    _ => {
                        if random(2) == 0 {
                            disk = (life.keep(), plain, model);
                        }
                        real += size;
                        (awake, asleep, is_counted) = (0, 0, false);
                        (plain, model) = (disk.1, disk.2);
                        life = Life::start(disk.0, look(0, 0, None));
                        offs += 1;
                    }
                }
                let clock = believed.then(|| shown(real, wrong));
                if let Some(clock) = clock {
                    if let (false, Some(expected)) = (is_counted, model) {
                        let off = clock.saturating_sub(expected);
                        plain += off.min(WEEK);
                        cuts += u32::from(off > WEEK);
                    }
                    (model, is_counted) = (Some(clock), true);
                }
                life.look(look(awake, asleep, clock));
                let expected = Kept {
                    passed: plain,
                    clock: model,
                };
                assert_eq!(life.keep(), expected);
            }
        }
        // All of them have really come.
        assert!(offs > 1_000 && sleeps > 1_000 && cuts > 1_000);
    }
}
