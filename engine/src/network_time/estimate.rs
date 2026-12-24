// SPDX-License-Identifier: Apache-2.0
//! Follows a clock on the network by limits that are always true.
//!
//! No message arrives before it was sent. So each message from there gives a lower limit
//! for the difference of both clocks, and each one to there an upper limit, whatever the
//! network did. Between two messages the limits loosen by how much the speeds of the
//! clocks can differ. That is learned too, in the same way: from limits some time apart.
//!
//! If a message cannot be true, the time or a speed changed, or the message is wrong. Then
//! new limits are collected from both ways, and what they say decides which it was.

use std::collections::VecDeque;

const BILLION: i128 = 1_000_000_000;
/// Most by which both clocks can differ in speed, in ns per second. Time services bend the
/// clock of a master by up to 500 of a million if they are gentle, and crystals add to that.
/// The local clock is one that they do not bend.
pub(super) const WIDE: i64 = 1_000_000;
/// By how much a speed can change against what was learned over the last seconds.
const STEADY: i64 = 50_000;
/// How often the limits are kept to learn the speed, and how many of them.
const KEEP_NS: u64 = 2_000_000_000;
const KEPT: usize = 16;
/// A jump counts only if so many messages agree, from both directions.
const CONFIRMED: u8 = 3;
/// Messages that were long on their way say little. They end a doubt only if both directions
/// together are at most so much less exact than before, or after a while.
const VAGUE: i64 = 2;
const VAGUE_NS: i64 = 2_000_000;
const DOUBT_MOST_NS: u64 = HOLD_NS;
/// While in doubt, the old time is still given for so long, but not as a certain one.
const HOLD_NS: u64 = 10_000_000_000;
/// So many messages in a row that seem to come this late make a question worth asking: the
/// time may have gone back, which they cannot prove.
const LATE: u8 = 3;
/// And for so long: a short jam of the network is no reason to doubt.
const LATE_FOR_NS: u64 = 300_000_000;
const LATE_NS: i64 = 1_000_000;
/// How late messages usually come is averaged over about this time.
const USUAL_NS: i64 = 10_000_000_000;
/// The offset that is given moves to the middle of the limits in about this time.
const CALM_NS: u64 = 4_000_000_000;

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

/// The tightest limit of each side. Both move apart by a range of speeds.
#[derive(Clone, Copy, Default)]
struct Pair {
    lower: Option<Limit>,
    upper: Option<Limit>,
}

impl Pair {
    fn take(&mut self, side: Side, new: Limit, now: u64, (slow, fast): (i64, i64)) {
        let (place, is_tighter) = match side {
            Side::Lower => {
                let old = self.lower.map(|old| old.moved(now, slow));
                let tighter = old.is_none_or(|old| new.moved(now, slow) >= old);
                (&mut self.lower, tighter)
            }
            Side::Upper => {
                let old = self.upper.map(|old| old.moved(now, fast));
                let tighter = old.is_none_or(|old| new.moved(now, fast) <= old);
                (&mut self.upper, tighter)
            }
        };
        if is_tighter {
            *place = Some(new);
        }
    }

    fn at(&self, now: u64, (slow, fast): (i64, i64)) -> Option<(i64, i64)> {
        Some((self.lower?.moved(now, slow), self.upper?.moved(now, fast)))
    }

    /// Whether no time at all fits both limits. The later one is compared with the other as it
    /// is, and not with both as they are now: that would hide small contradictions. So a message
    /// that contradicts a time that was given always contradicts the limits behind it too.
    fn contradicts(&self, side: Side, new: Limit, (slow, fast): (i64, i64)) -> bool {
        let is_apart = |lower: Limit, upper: Limit| match lower.at >= upper.at {
            true => lower.ns > upper.moved(lower.at, fast),
            false => lower.moved(upper.at, slow) > upper.ns,
        };
        match side {
            Side::Lower => self.upper.is_some_and(|upper| is_apart(new, upper)),
            Side::Upper => self.lower.is_some_and(|lower| is_apart(lower, new)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Cause {
    /// Several messages in a row came late. Perhaps the time went back.
    Late,
    /// Something is only possible if a clock changed its speed.
    Speed,
    /// Something is not possible at any speed.
    Time,
}

/// Something does not fit. New limits are collected, and in the end only those count: they are
/// true whatever happened.
struct Doubt {
    cause: Cause,
    /// The message that is not possible at any speed.
    first: Option<(Side, Limit)>,
    since: u64,
    fresh: Pair,
    /// Messages that agree with each other.
    count: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Change {
    None,
    /// The time may have changed. Ask at once, and forget a question from before this.
    Doubt,
    /// Still in doubt, or perhaps late. An answer is needed, also to an open question.
    Ask,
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

const ANY: (i64, i64) = (-WIDE, WIDE);

pub(super) struct Estimator {
    limits: Pair,
    /// The same without trust in the learned speed.
    wide: Pair,
    /// Slowest and fastest speed that is possible.
    rate: (i64, i64),
    /// Time, lower and upper limit.
    kept: VecDeque<(u64, i64, i64)>,
    doubt: Option<Doubt>,
    late: u8,
    /// The lower limit from when the first message came late, and when that was.
    floor: Option<(Limit, u64)>,
    /// By how much messages usually come later than the best ones, and when that was looked at
    /// last. What is usual in this network is no reason to doubt.
    usual: i64,
    usual_at: u64,
    /// The range of speeds that is certain without `kept`.
    known_rate: (i64, i64),
    /// Added to the error because this program stood still, until there was a message each
    /// way after `loose_since`.
    loose: u64,
    loose_since: u64,
    renewed: [bool; 2],
    /// The offset that was given last.
    steady: Option<Limit>,
}

impl Default for Estimator {
    fn default() -> Self {
        Self {
            limits: Pair::default(),
            wide: Pair::default(),
            rate: ANY,
            kept: VecDeque::new(),
            doubt: None,
            late: 0,
            floor: None,
            usual: 0,
            usual_at: 0,
            known_rate: ANY,
            loose: 0,
            loose_since: 0,
            renewed: [true; 2],
            steady: None,
        }
    }
}

impl Estimator {
    /// At `at`, network time minus local time was at least or at most `ns`. `now` is not
    /// before `at`, nor before any earlier `now`.
    pub(super) fn submit(&mut self, side: Side, at: u64, ns: i64, now: u64) -> Change {
        let new = Limit { at, ns };
        let contradiction = self.contradiction(side, new);
        if let Some(mut doubt) = self.doubt.take() {
            if let (Cause::Late, Some(cause)) = (doubt.cause, contradiction) {
                self.begin(cause, Some((side, new)), now);
                return Change::Doubt;
            }
            if doubt.cause == Cause::Late && side == Side::Lower && !self.is_late(new, now) {
                // The time did not go back. So what was known is still true.
                self.late = 0;
                self.floor = None;
                let known = [
                    (Side::Lower, doubt.fresh.lower),
                    (Side::Upper, doubt.fresh.upper),
                    (side, Some(new)),
                ];
                let mut is_steady = true;
                for (side, limit) in known {
                    is_steady &= limit.is_none_or(|limit| self.accept(side, limit, now));
                }
                return self.after(is_steady, now);
            }
            if let Some(cause) = contradiction {
                doubt.cause = doubt.cause.max(cause);
                if cause == Cause::Time {
                    doubt.first = doubt.first.or(Some((side, new)));
                }
            }
            return self.resolve(doubt, side, new, now);
        }
        if let Some(cause) = contradiction {
            self.begin(cause, Some((side, new)), now);
            return Change::Doubt;
        }
        if side == Side::Lower {
            if !self.is_late(new, now) {
                self.late = 0;
                self.floor = None;
            } else {
                self.late = self.late.saturating_add(1);
                if self.floor.is_none() {
                    self.floor = self.limits.lower.map(|lower| (lower, now));
                }
                let is_long = self
                    .floor
                    .is_some_and(|(_, since)| now.saturating_sub(since) >= LATE_FOR_NS);
                if self.late >= LATE && is_long {
                    self.begin(Cause::Late, None, now);
                    return Change::Ask;
                }
            }
        }
        let is_steady = self.accept(side, new, now);
        self.after(is_steady, now)
    }

    fn after(&mut self, is_steady: bool, now: u64) -> Change {
        if is_steady {
            return Change::None;
        }
        self.begin(Cause::Speed, None, now);
        Change::Doubt
    }

    fn contradiction(&self, side: Side, new: Limit) -> Option<Cause> {
        if self.wide.contradicts(side, new, ANY) {
            return Some(Cause::Time);
        }
        let is_strange = self.limits.contradicts(side, new, self.rate);
        is_strange.then_some(Cause::Speed)
    }

    /// The message that leads to a doubt can itself be from before a change. So it does not
    /// help to end it.
    fn begin(&mut self, cause: Cause, first: Option<(Side, Limit)>, now: u64) {
        self.doubt = Some(Doubt {
            cause,
            first: first.filter(|_| cause == Cause::Time),
            since: now,
            fresh: Pair::default(),
            count: 0,
        });
    }

    /// Whether this seems to come from an earlier time than the best messages lately. That is
    /// measured from where it was when the first one came late.
    fn is_late(&mut self, new: Limit, now: u64) -> bool {
        let middle = (self.rate.0 + self.rate.1) / 2;
        let floor = self.floor.map(|(floor, _)| floor).or(self.limits.lower);
        let lateness = floor.map_or(0, |floor| {
            floor
                .moved(now, middle)
                .saturating_sub(new.moved(now, middle))
        });
        let passed = now.saturating_sub(self.usual_at).min(USUAL_NS as u64 / 8) as i64;
        self.usual_at = now;
        // A jump back moves this too, but far too slowly to hide itself.
        let away = i128::from(lateness.clamp(0, VAGUE_NS * 8) - self.usual);
        self.usual += (away * i128::from(passed) / i128::from(USUAL_NS)) as i64;
        lateness > LATE_NS + 2 * self.usual
    }

    /// `false` if the speed was not steady.
    fn accept(&mut self, side: Side, new: Limit, now: u64) -> bool {
        self.limits.take(side, new, now, self.rate);
        self.wide.take(side, new, now, ANY);
        if new.at >= self.loose_since {
            self.renewed[side as usize] = true;
        }
        if self.renewed == [true; 2] {
            self.loose = 0;
        }
        // Just after an answer both limits are tight, and say the most about the speed.
        side == Side::Lower || self.learn(now)
    }

    /// One more message after one that does not fit.
    fn resolve(&mut self, mut doubt: Doubt, side: Side, new: Limit, now: u64) -> Change {
        // The answer to a question from before a jump forward says nothing about the time now.
        // After a jump back it does, and that is what late messages may mean.
        if doubt.cause != Cause::Late && new.at < doubt.since {
            self.doubt = Some(doubt);
            return Change::Ask;
        }
        if doubt.fresh.contradicts(side, new, ANY) {
            // One of the two is wrong. The later one counts.
            doubt.fresh = Pair::default();
            doubt.count = 0;
        }
        doubt.count = doubt.count.saturating_add(1);
        doubt.fresh.take(side, new, now, ANY);
        let fresh = doubt.fresh;
        let Some((lower, upper)) = fresh.at(now, ANY) else {
            self.doubt = Some(doubt);
            return Change::Ask;
        };
        let old = self.limits.at(now, self.rate);
        let agrees = |old: Option<(i64, i64)>| {
            old.is_none_or(|(old_lower, old_upper)| lower <= old_upper && old_lower <= upper)
        };
        // Either the same as before, or one of the speeds changed.
        let is_possible = agrees(old) || agrees(self.wide.at(now, ANY));
        let before = old.map_or(0, |(lower, upper)| upper.saturating_sub(lower));
        let is_wide = upper.saturating_sub(lower) > before.saturating_mul(VAGUE).max(VAGUE_NS);
        // It fits the old time, and also the message that did not.
        let fits_both = doubt
            .first
            .is_some_and(|(side, first)| is_possible && !fresh.contradicts(side, first, ANY));
        let is_vague = is_wide || fits_both;
        let is_young = now.saturating_sub(doubt.since) < DOUBT_MOST_NS;
        if is_vague && is_young || !is_possible && doubt.count < CONFIRMED {
            self.doubt = Some(doubt);
            return Change::Ask;
        }
        // If it cannot be said whether the time jumped, others must begin anew.
        // A change of speed that is large enough to explain it is far less likely than a jump,
        // and whoever begins anew without need loses little.
        let is_jump = !agrees(old) || !is_possible || is_vague && doubt.cause == Cause::Time;
        // The speed that was learned stays only if nothing changed, as after one wrong message.
        // A message that was long on its way can hide a part of a jump before the first one
        // that shows it. That part would have been taken for speed.
        let rate = match doubt.cause != Cause::Speed && !is_vague && agrees(old) {
            true => self.rate,
            false => ANY,
        };
        *self = Self {
            limits: fresh,
            wide: fresh,
            rate,
            known_rate: rate,
            usual: self.usual,
            usual_at: self.usual_at,
            steady: self.steady.filter(|_| !is_jump),
            ..Self::default()
        };
        match is_jump {
            true => Change::Jump,
            false => Change::None,
        }
    }

    /// A message does not fit, so the master is to be asked soon. Late ones alone may be only a
    /// busy network.
    pub(super) fn is_contradicted(&self) -> bool {
        let cause = self.doubt.as_ref().map(|doubt| doubt.cause);
        cause.is_some_and(|cause| cause != Cause::Late)
    }

    /// Whether the time that is given is certain. Otherwise something does not fit.
    pub(super) fn is_certain(&self) -> bool {
        self.doubt.is_none()
    }

    /// This program stood still for `gap`. What was learned about the speed is not trusted for
    /// that time. The limits themselves stay, so that a message that waited meanwhile cannot
    /// hide a jump behind it.
    pub(super) fn stalled(&mut self, gap: u64, now: u64) {
        let loose = (u128::from(gap) * 2 * WIDE as u128).div_ceil(BILLION as u128);
        self.loose = self.loose.saturating_add(loose as u64);
        self.loose_since = now;
        self.renewed = [false; 2];
    }

    /// `false` if the speed was not steady.
    fn learn(&mut self, now: u64) -> bool {
        let Some((lower, upper)) = self.limits.at(now, self.rate) else {
            return true;
        };
        if self
            .kept
            .back()
            .is_some_and(|last| now.saturating_sub(last.0) < KEEP_NS)
        {
            return true;
        }
        let (mut slow, mut fast) = self.known_rate;
        for &(then, old_lower, old_upper) in &self.kept {
            let passed = i128::from(now - then);
            let rate = |ns: i64| (i128::from(ns) * BILLION).div_euclid(passed) as i64;
            slow = slow.max(rate(lower.saturating_sub(old_upper)) - STEADY);
            fast = fast.min(rate(upper.saturating_sub(old_lower)) + 1 + STEADY);
        }
        if self.kept.len() == KEPT {
            self.kept.pop_front();
            // Everything that is kept comes from after the last doubt.
            self.known_rate = ANY;
        }
        if slow > fast {
            return false;
        }
        self.kept.push_back((now, lower, upper));
        // The limits themselves become points of now, so that a new speed counts from now.
        self.limits = Pair {
            lower: Some(Limit { at: now, ns: lower }),
            upper: Some(Limit { at: now, ns: upper }),
        };
        self.rate = (slow, fast);
        true
    }

    /// Like `mapping`, but steady: the middle of the limits moves with each message, although
    /// the time does not. So this follows it slowly, and never leaves the limits.
    pub(super) fn steady(&mut self, now: u64) -> Option<Mapping> {
        let Some(mut mapping) = self.mapping(now) else {
            self.steady = None;
            return None;
        };
        if let Some(last) = self.steady {
            let kept = last.moved(now, mapping.rate);
            let away = i128::from(mapping.offset) - i128::from(kept);
            let passed = i128::from(now.saturating_sub(last.at).min(CALM_NS));
            let moved = kept.saturating_add((away * passed / i128::from(CALM_NS)) as i64);
            let (lowest, highest) = (
                mapping.offset.saturating_sub_unsigned(mapping.error),
                mapping.offset.saturating_add_unsigned(mapping.error),
            );
            let steady = moved.clamp(lowest, highest);
            mapping.error += steady.abs_diff(mapping.offset);
            mapping.offset = steady;
        }
        mapping.error = mapping.error.saturating_add(self.loose);
        self.steady = Some(Limit {
            at: now,
            ns: mapping.offset,
        });
        Some(mapping)
    }

    /// `None` until there was a message each way, and while the time is unknown.
    fn mapping(&self, now: u64) -> Option<Mapping> {
        // In doubt, the old time goes on. It is not certain any more.
        let is_over = |doubt: &Doubt| now.saturating_sub(doubt.since) > HOLD_NS;
        if self.doubt.as_ref().is_some_and(is_over) {
            return None;
        }
        mapping(now, self.limits.at(now, self.rate)?, self.rate)
    }
}

fn mapping(now: u64, (lower, upper): (i64, i64), (slow, fast): (i64, i64)) -> Option<Mapping> {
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
                if let Some(mapping) = self.estimator.steady(sent + 100 * MS) {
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

        fn submit(&mut self, side: Side, at: u64, ns: i64, now: u64) -> Change {
            let change = self.estimator.submit(side, at, ns, now);
            self.jumps += usize::from(change == Change::Jump);
            change
        }
    }

    #[test]
    fn the_true_time_is_always_within_the_limits_and_they_get_tight() {
        for rate in [0, 40_000, -90_000, 400_000] {
            let mut world = World::new(rate);
            let worst = world.run(1, 120, 200_000);
            println!("{rate}: {worst} ns");
            // An average message needs 120 us. A second without a question adds 50 us, and
            // the steady time can lie beside the middle of the limits.
            assert!(worst < 250_000, "{rate}: {worst}");
            assert_eq!(world.jumps, 0);
        }
    }

    /// Ten seconds after a change. One message each 125 ms, and a question as often as given,
    /// or at once if it is wanted. Returns for how long and by how much a claim was false, and
    /// until when.
    fn after(world: &mut World, start: u64, delay: u64, every: u64) -> (u64, u64, u64) {
        const TURN: u64 = 5 * MS;
        let (mut false_for, mut beyond, mut last) = (0, 0, 0);
        let (mut asked, mut wanted) = (start, false);
        for turn in 1..2_000 {
            let now = start + turn * TURN;
            if turn % 25 == 0 {
                let sent = now - world.delay(delay).min(4 * MS);
                let limit = world.truth(sent) - (now - sent) as i64;
                wanted |= world.submit(Side::Lower, now, limit, now) != Change::None;
            }
            if now - asked >= every || (wanted && now - asked >= 125 * MS) {
                (asked, wanted) = (now, false);
                let arrived = now + world.delay(delay).min(2 * MS);
                let limit = world.truth(arrived) + (arrived - now) as i64;
                let change = world.submit(Side::Upper, now, limit, now + 4 * MS);
                wanted |= matches!(change, Change::Doubt | Change::Ask);
            }
            let now = now + 4 * MS;
            let is_certain = world.estimator.is_certain();
            let mapping = world.estimator.steady(now).filter(|_| is_certain);
            if let Some(mapping) = mapping {
                let wrong = mapping.offset.abs_diff(world.truth(now));
                if wrong > mapping.error {
                    false_for += TURN;
                    beyond = beyond.max(wrong - mapping.error);
                    last = now - start;
                }
            }
        }
        (false_for, beyond, last)
    }

    #[test]
    fn a_new_speed_is_learned_and_a_small_change_is_no_jump() {
        for (new, delay) in [
            (50_000, 200_000),
            (500_000, 200_000),
            (-460_000, 200_000),
            (50_000, 1_000_000),
            (500_000, 1_000_000),
        ] {
            let (mut worst_for, mut worst, mut worst_last, mut jumps) = (0, 0, 0, 0);
            for seed in 1..=40 {
                let mut world = World::new(20_000);
                world.random = seed * 7_919;
                world.run(1, 60, delay);
                let start = 61 * SECOND;
                let at = world.truth(start);
                world.rate = new;
                world.offset += at - world.truth(start);
                let (false_for, beyond, last) = after(&mut world, start, delay, SECOND);
                // Only a change within what counts as steady is surely no jump.
                assert!(new != 50_000 || world.jumps == 0, "{new} {delay} {seed}");
                assert!(world.jumps <= 2, "{new} {delay} {seed}");
                jumps += u32::from(world.jumps > 0);
                worst_for = worst_for.max(false_for);
                worst = worst.max(beyond);
                worst_last = worst_last.max(last);
            }
            println!(
                "speed {new}, delay {delay}: false for {} ms, until {} ms, by {} us, jump in {jumps}",
                worst_for / MS,
                worst_last / MS,
                worst / 1_000
            );
            assert!(worst_last < 3 * SECOND && worst < MS, "{new} {delay}");
        }
    }

    #[test]
    fn a_jump_is_noticed_and_the_claim_is_soon_true_again() {
        let sizes = [300, 1_000, 1_500, 5_000, 1_000_000];
        for (us, every) in sizes
            .into_iter()
            .flat_map(|us| [us, -us])
            .flat_map(|us| [(us, SECOND), (us, 16 * SECOND)])
        {
            let (mut worst_for, mut worst, mut worst_last, mut reported) = (0, 0, 0, 0);
            for seed in 1..=40 {
                let mut world = World::new(20_000);
                world.random = seed * 7_919;
                world.run(1, 60, 200_000);
                world.offset += us * 1_000;
                let (false_for, beyond, last) = after(&mut world, 61 * SECOND, 200_000, every);
                worst_for = worst_for.max(false_for);
                worst = worst.max(beyond);
                worst_last = worst_last.max(last);
                reported += usize::from(world.jumps > 0);
                assert!(world.jumps <= 1, "{us} {seed}");
            }
            println!(
                "jump {us} us, asks each {} s: false for {} ms, until {} ms, by {} us, \
                 reported in {reported} of 40",
                every / SECOND,
                worst_for / MS,
                worst_last / MS,
                worst / 1_000
            );
            // Up to 1 ms, a jump back cannot be told from messages that come late.
            if us >= 1_000 || us <= -1_500 {
                assert!(worst_last < 600 * MS, "{us}: {worst_last}");
            } else if every == SECOND {
                assert!(worst_last < 6 * SECOND, "{us}: {worst_last}");
            }
            if us.abs() >= 1_500 {
                assert_eq!(reported, 40, "{us}");
            }
        }
    }

    #[test]
    fn one_wrong_message_does_little_harm() {
        for us in [300, 900, 1_500, 1_000_000, 5_000_000_i64] {
            for side in [Side::Lower, Side::Upper] {
                let (mut worst_for, mut worst, mut jumps) = (0, 0, 0);
                for seed in 1..=40 {
                    let mut world = World::new(20_000);
                    world.random = seed * 7_919;
                    world.run(1, 60, 200_000);
                    let start = 61 * SECOND;
                    let wrong = match side {
                        Side::Lower => us,
                        Side::Upper => -us,
                    };
                    let limit = world.truth(start) + wrong * 1_000;
                    world.submit(side, start, limit, start);
                    let (false_for, beyond, _) = after(&mut world, start, 200_000, SECOND);
                    worst_for = worst_for.max(false_for);
                    worst = worst.max(beyond);
                    jumps += world.jumps;
                }
                println!(
                    "{side:?} wrong by {us} us: false for {} ms, by {} us, {jumps} jumps",
                    worst_for / MS,
                    worst / 1_000
                );
                assert_eq!(jumps, 0, "{side:?} {us}");
                assert!(worst_for < 300 * MS && worst < 300_000, "{side:?} {us}");
            }
        }
    }

    #[test]
    fn the_time_moves_less_than_half_as_far_as_the_middle_of_its_limits() {
        // The largest step between two looks, each corrected by the true drift.
        let largest = |steady: bool| {
            let mut world = World::new(20_000);
            let (mut worst, mut last) = (0, None);
            for turn in 0..960_u64 {
                let sent = SECOND + turn * 125 * MS;
                let heard = sent + world.delay(1_000_000);
                let limit = world.truth(sent) - (heard - sent) as i64;
                world.submit(Side::Lower, heard, limit, heard);
                if turn % 8 == 3 {
                    let asked = heard + MS;
                    let arrived = asked + world.delay(1_000_000);
                    let limit = world.truth(arrived) + (arrived - asked) as i64;
                    world.submit(Side::Upper, asked, limit, arrived + MS);
                }
                let now = sent + 100 * MS;
                let mapping = match steady {
                    true => world.estimator.steady(now),
                    false => world.estimator.mapping(now),
                };
                let Some(mapping) = mapping else { continue };
                let wrong = mapping.offset - world.truth(now);
                assert!(wrong.unsigned_abs() <= mapping.error);
                if let Some(last) = last.replace(wrong).filter(|_| turn > 240) {
                    worst = worst.max(wrong.abs_diff(last));
                }
            }
            worst
        };
        let (middle, steady) = (largest(false), largest(true));
        println!("largest step: {middle} ns in the middle, {steady} ns given");
        assert!(steady * 2 < middle);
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
