// SPDX-License-Identifier: Apache-2.0
//! Follows a clock on the network by limits that are always true.
//!
//! No message arrives before it was sent. So each message from there gives a lower limit
//! for the difference of both clocks, and each one to there an upper limit, whatever the
//! network did. Between two messages the limits loosen by how much the speeds of the
//! clocks can differ. That is learned too, in the same way: from limits some time apart.

use std::collections::VecDeque;

const BILLION: i128 = 1_000_000_000;
/// Most by which both clocks can differ in speed, in ns per second. Time services bend the
/// clock of this computer by up to 500 of a million, and its crystal adds to that.
const WIDE: i64 = 1_000_000;
/// By how much a speed can change against what was learned over the last seconds.
const STEADY: i64 = 10_000;
/// How often the limits are kept to learn the speed, and how many of them.
const KEEP_NS: u64 = 2_000_000_000;
const KEPT: usize = 16;

/// A limit of the network time minus the local time, true at one local time.
#[derive(Clone, Copy)]
struct Limit {
    at: u64,
    ns: i64,
}

impl Limit {
    fn moved(self, now: u64, rate: i64) -> i64 {
        let moved = i128::from(now) - i128::from(self.at);
        let moved = (moved * i128::from(rate)).div_euclid(BILLION);
        self.ns.saturating_add(moved as i64)
    }
}

/// Which side a limit is on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Side {
    Lower,
    Upper,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Change {
    None,
    /// This cannot be true. If the next one of its side says so too, it is a jump.
    Doubt,
    /// The network time jumped. What was known is dropped.
    Jump,
}

/// Network time minus local time, at one local time and near it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Mapping {
    pub(super) at: u64,
    pub(super) offset: i64,
    pub(super) error: u64,
    /// Network time gains so many ns per second of local time.
    pub(super) rate: i64,
    pub(super) rate_error: u64,
}

pub(super) struct Estimator {
    lower: Option<Limit>,
    upper: Option<Limit>,
    /// Slowest and fastest speed that is possible.
    rate: (i64, i64),
    /// Time, lower and upper limit.
    kept: VecDeque<(u64, i64, i64)>,
    /// How often in a row a limit of each side could not be true.
    strikes: [u8; 2],
}

impl Default for Estimator {
    fn default() -> Self {
        Self {
            lower: None,
            upper: None,
            rate: (-WIDE, WIDE),
            kept: VecDeque::new(),
            strikes: [0; 2],
        }
    }
}

impl Estimator {
    /// At `at`, network time minus local time was at least or at most `ns`. `now` is not
    /// before `at`, nor before any earlier `now`.
    pub(super) fn submit(&mut self, side: Side, at: u64, ns: i64, now: u64) -> Change {
        let new = Limit { at, ns };
        if self.contradicts(side, new, now, self.rate) {
            if self.contradicts(side, new, now, (-WIDE, WIDE)) {
                // One wrong message is dropped. The second one is believed.
                let strikes = &mut self.strikes[side as usize];
                *strikes += 1;
                if *strikes < 2 {
                    return Change::Doubt;
                }
                *self = Self::default();
                self.take(side, new, now);
                return Change::Jump;
            }
            // Only the speed changed.
            self.rate = (-WIDE, WIDE);
            self.kept.clear();
        }
        self.strikes[side as usize] = 0;
        self.take(side, new, now);
        self.learn(now);
        Change::None
    }

    fn contradicts(&self, side: Side, new: Limit, now: u64, (slow, fast): (i64, i64)) -> bool {
        match side {
            Side::Lower => self
                .upper
                .is_some_and(|upper| new.moved(now, slow) > upper.moved(now, fast)),
            Side::Upper => self
                .lower
                .is_some_and(|lower| new.moved(now, fast) < lower.moved(now, slow)),
        }
    }

    /// Keeps the tighter one.
    fn take(&mut self, side: Side, new: Limit, now: u64) {
        let (slow, fast) = self.rate;
        match side {
            Side::Lower => {
                let old = self.lower.map(|old| old.moved(now, slow));
                if old.is_none_or(|old| new.moved(now, slow) >= old) {
                    self.lower = Some(new);
                }
            }
            Side::Upper => {
                let old = self.upper.map(|old| old.moved(now, fast));
                if old.is_none_or(|old| new.moved(now, fast) <= old) {
                    self.upper = Some(new);
                }
            }
        }
    }

    fn limits(&self, now: u64) -> Option<(i64, i64)> {
        let (slow, fast) = self.rate;
        Some((self.lower?.moved(now, slow), self.upper?.moved(now, fast)))
    }

    fn learn(&mut self, now: u64) {
        let Some((lower, upper)) = self.limits(now) else {
            return;
        };
        if self
            .kept
            .back()
            .is_some_and(|last| now.saturating_sub(last.0) < KEEP_NS)
        {
            return;
        }
        let (mut slow, mut fast) = (-WIDE, WIDE);
        for &(then, old_lower, old_upper) in &self.kept {
            let passed = i128::from(now - then);
            let rate = |ns: i64| (i128::from(ns) * BILLION).div_euclid(passed) as i64;
            slow = slow.max(rate(lower.saturating_sub(old_upper)) - STEADY);
            fast = fast.min(rate(upper.saturating_sub(old_lower)) + 1 + STEADY);
        }
        if self.kept.len() == KEPT {
            self.kept.pop_front();
        }
        if slow > fast {
            // The speed was not steady. Learn it again.
            (slow, fast) = (-WIDE, WIDE);
            self.kept.clear();
        }
        self.kept.push_back((now, lower, upper));
        // The limits themselves become points of now, so that a new speed counts from now.
        self.lower = Some(Limit { at: now, ns: lower });
        self.upper = Some(Limit { at: now, ns: upper });
        self.rate = (slow, fast);
    }

    /// `None` until there was a message each way.
    pub(super) fn mapping(&self, now: u64) -> Option<Mapping> {
        let (lower, upper) = self.limits(now)?;
        let (slow, fast) = self.rate;
        let width = upper.abs_diff(lower);
        Some(Mapping {
            at: now,
            offset: lower.saturating_add_unsigned(width / 2),
            // One more, because clocks are read in whole ns.
            error: width.div_ceil(2) + 1,
            rate: (slow + fast) / 2,
            rate_error: fast.abs_diff(slow).div_ceil(2) + 1,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000_000_000;
    const MS: u64 = 1_000_000;

    /// A remote clock at another speed, and a network with random delays.
    struct World {
        offset: i64,
        /// In ns per second.
        rate: i64,
        random: u64,
        estimator: Estimator,
        jumps: usize,
    }

    impl World {
        fn new(rate: i64) -> Self {
            Self {
                offset: 1_800_000_000 * SECOND as i64,
                rate,
                random: 1,
                estimator: Estimator::default(),
                jumps: 0,
            }
        }

        fn truth(&self, now: u64) -> i64 {
            let drift = i128::from(now) * i128::from(self.rate) / BILLION;
            self.offset + drift as i64
        }

        fn delay(&mut self, most: u64) -> u64 {
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            20_000 + self.random % most
        }

        /// 8 messages from there and one each way per second. Returns the largest error
        /// that was claimed in the second half.
        fn run(&mut self, from: u64, seconds: u64, delay: u64) -> u64 {
            let mut worst = 0;
            for turn in 0..seconds * 8 {
                let sent = from * SECOND + turn * 125 * MS;
                let heard = sent + self.delay(delay);
                let limit = self.truth(sent) - (heard - sent) as i64;
                self.submit(Side::Lower, heard, limit, heard);
                if turn % 8 == 3 {
                    let asked = heard + MS;
                    let arrived = asked + self.delay(delay);
                    let limit = self.truth(arrived) + (arrived - asked) as i64;
                    self.submit(Side::Upper, asked, limit, arrived + MS);
                }
                if let Some(mapping) = self.estimator.mapping(sent + 100 * MS) {
                    if turn > seconds * 4 {
                        worst = worst.max(mapping.error);
                    }
                    let wrong = mapping.offset.abs_diff(self.truth(mapping.at));
                    assert!(wrong <= mapping.error, "{turn}: {wrong} {}", mapping.error);
                    let wrong = mapping.rate.abs_diff(self.rate);
                    assert!(wrong <= mapping.rate_error, "{turn}: rate {wrong}");
                }
            }
            worst
        }

        fn submit(&mut self, side: Side, at: u64, ns: i64, now: u64) {
            self.jumps += usize::from(self.estimator.submit(side, at, ns, now) == Change::Jump);
        }
    }

    #[test]
    fn the_true_time_is_always_within_the_limits_and_they_get_tight() {
        for rate in [0, 40_000, -90_000, 400_000] {
            let mut world = World::new(rate);
            let worst = world.run(1, 120, 200_000);
            println!("{rate}: {worst} ns");
            // An average message needs 120 us. This must be nearly as good at any time,
            // although there is only one question a second.
            assert!(worst < 150_000, "{rate}: {worst}");
            assert_eq!(world.jumps, 0);
        }
    }

    #[test]
    fn a_new_speed_is_learned_without_a_jump() {
        let mut world = World::new(20_000);
        world.run(1, 60, 200_000);
        let at = world.truth(61 * SECOND);
        world.rate = -300_000;
        world.offset += at - world.truth(61 * SECOND);
        // Until it is noticed, the limits may be wrong. That is a known weakness.
        for turn in 0..32 {
            let sent = 61 * SECOND + turn * 125 * MS;
            let heard = sent + world.delay(200_000);
            let limit = world.truth(sent) - (heard - sent) as i64;
            world.submit(Side::Lower, heard, limit, heard);
            let limit = world.truth(heard + 40_000) + 20_000;
            world.submit(Side::Upper, heard + 20_000, limit, heard + 60_000);
        }
        let worst = world.run(65, 60, 200_000);
        assert!(worst < 150_000, "{worst}");
        assert_eq!(world.jumps, 0);
    }

    #[test]
    fn a_jump_is_found_both_ways_and_one_wrong_message_is_not_one() {
        for jump in [SECOND as i64, -(SECOND as i64)] {
            let mut world = World::new(0);
            world.run(1, 20, 200_000);
            let now = 21 * SECOND;
            let wrong = world.truth(now) + 5 * jump;
            let side = if jump > 0 { Side::Lower } else { Side::Upper };
            world.submit(side, now, wrong, now);
            assert_eq!(world.jumps, 0);
            world.offset += jump;
            // Checks against the truth only once the jump was found.
            for turn in 0..4 {
                let now = now + (turn + 1) * MS;
                let truth = world.truth(now);
                world.submit(Side::Lower, now, truth - 50_000, now);
                world.submit(Side::Upper, now, truth + 50_000, now);
            }
            assert_eq!(world.jumps, 1, "{jump}");
            world.run(22, 20, 200_000);
            assert_eq!(world.jumps, 1);
        }
    }

    #[test]
    fn one_way_alone_says_nothing() {
        let mut estimator = Estimator::default();
        for turn in 1..10 {
            estimator.submit(Side::Lower, turn, 5, turn);
        }
        assert_eq!(estimator.mapping(20), None);
    }
}
