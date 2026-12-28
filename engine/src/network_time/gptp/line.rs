// SPDX-License-Identifier: Apache-2.0
//! The time of a clock from exact measurements: a straight line through the last ones.
//!
//! With gPTP, the way to the neighbour is known and each message has the time at which it passed
//! the network card. So each one gives the time itself, and not only a limit as with PTP over an
//! ordinary network, for which [`Estimator`](super::super::estimate::Estimator) is made.

use super::super::estimate::Mapping;
use std::collections::VecDeque;

const BILLION: f64 = 1e9;
/// Four seconds with 8 messages a second. Over that time, the speed of a crystal is steady.
const KEPT: usize = 32;
/// Before that (1.5 s), nothing is said: the first few can all be wrong in the same way.
const LEAST: usize = 12;
/// From here on, one that does not lie on the line is doubted.
const CHECKED: usize = 4;
/// So much can the speed change within the time that is looked at, in parts of a billion: a card
/// that becomes warm. It is added to the error.
const STEADY_PPB: f64 = 500.0;
/// No two clocks here differ by more, in parts of a billion.
const MOST_PPB: f64 = 1_000_000.0;
/// So many measurements in a row that agree with each other and not with the line are a jump.
const JUMP: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Fits {
    Yes,
    /// It does not lie on the line. Perhaps the time jumped.
    No,
    /// It did. Everything before is forgotten.
    Jump,
}

#[derive(Default)]
pub(super) struct Line {
    /// Local time, and network time minus local time.
    kept: VecDeque<(u64, i64)>,
    strange: VecDeque<(u64, i64)>,
    fit: Option<Fit>,
}

#[derive(Clone, Copy)]
struct Fit {
    at: u64,
    offset: i64,
    ppb: f64,
    /// The largest distance of a measurement from the line, in ns.
    off: f64,
    /// Over how long it was measured, in ns.
    long: f64,
}

impl Fit {
    /// The offset itself is far larger than an `f64` can hold exactly: it would be rounded to 256
    /// ns. So only what changes is calculated in one.
    fn at(&self, now: u64) -> i64 {
        let since = now.wrapping_sub(self.at) as i64 as f64;
        let moved = (since * self.ppb / BILLION).round() as i64;
        self.offset.saturating_add(moved)
    }

    /// Difference between this measurement and the line.
    fn away(&self, (at, offset): (u64, i64)) -> f64 {
        let since = at.wrapping_sub(self.at) as i64 as f64;
        offset.wrapping_sub(self.offset) as f64 - since * self.ppb / BILLION
    }

    fn rate_error(&self) -> f64 {
        STEADY_PPB + 2.0 * self.off / self.long.max(1.0) * BILLION
    }

    /// `None` if these cannot be from two clocks.
    fn of(points: &VecDeque<(u64, i64)>) -> Option<Self> {
        let &(at, base) = points.back()?;
        let count = points.len() as f64;
        let near = |&(then, offset): &(u64, i64)| {
            let before = then.wrapping_sub(at) as i64 as f64;
            (before, offset.saturating_sub(base) as f64)
        };
        let (mut x, mut y) = (0.0, 0.0);
        for (before, offset) in points.iter().map(near) {
            x += before / count;
            y += offset / count;
        }
        let (mut xx, mut xy) = (0.0, 0.0);
        for (before, offset) in points.iter().map(near) {
            xx += (before - x) * (before - x);
            xy += (before - x) * (offset - y);
        }
        let ppb = if xx > 0.0 { xy / xx * BILLION } else { 0.0 };
        if ppb.abs() > MOST_PPB {
            return None;
        }
        let mut fit = Self {
            at,
            offset: base.saturating_add((y - x * ppb / BILLION).round() as i64),
            ppb,
            off: 0.0,
            long: at.wrapping_sub(points.front()?.0) as f64,
        };
        let away = points.iter().map(|point| fit.away(*point).abs());
        fit.off = away.fold(0.0, f64::max);
        Some(fit)
    }
}

impl Line {
    /// At `at`, network time minus local time was `offset`, and at most `unsure` ns off.
    pub(super) fn add(&mut self, at: u64, offset: i64, unsure: u64) -> Fits {
        if self.kept.back().is_some_and(|last| at <= last.0) {
            return Fits::No;
        }
        let point = (at, offset);
        if let Some(fit) = self.fit.filter(|_| self.kept.len() >= CHECKED) {
            let since = at.wrapping_sub(fit.at) as f64;
            let allowed = 2.0 * (fit.off + 2.0 * unsure as f64);
            if fit.away(point).abs() > allowed + since * fit.rate_error() / BILLION {
                self.strange.push_back(point);
                if self.strange.len() < JUMP {
                    return Fits::No;
                }
                // Do they agree with each other?
                let is_new = Fit::of(&self.strange).is_some_and(|new| new.off <= allowed);
                if !is_new {
                    self.strange.pop_front();
                    return Fits::No;
                }
                self.kept = std::mem::take(&mut self.strange);
                self.fit = Fit::of(&self.kept);
                return Fits::Jump;
            }
        }
        self.strange.clear();
        if self.kept.len() == KEPT {
            self.kept.pop_front();
        }
        self.kept.push_back(point);
        let fit = Fit::of(&self.kept);
        if fit.is_none() {
            // The first few already do not go together.
            self.kept.drain(..self.kept.len() - 1);
        }
        self.fit = fit;
        if fit.is_some() {
            Fits::Yes
        } else {
            Fits::No
        }
    }

    /// Whether the last measurement fitted.
    pub(super) fn is_certain(&self) -> bool {
        self.strange.is_empty()
    }

    /// `unsure` is by how much all measurements together can be off.
    pub(super) fn mapping(&self, now: u64, unsure: u64) -> Option<Mapping> {
        let fit = self.fit.filter(|_| self.kept.len() >= LEAST)?;
        let since = now.saturating_sub(fit.at) as f64;
        let error = fit.off + since * fit.rate_error() / BILLION;
        Some(Mapping {
            at: now,
            offset: fit.at(now),
            error: unsure.saturating_add(error.ceil() as u64 + 1),
            rate: fit.ppb.round() as i64,
            rate_error: fit.rate_error().ceil() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TURN: u64 = 125_000_000;
    /// Far from 0, as the real one.
    const BASE: i64 = 1_800_000_000_000_000_001;

    fn offset(at: u64, ppb: i64) -> i64 {
        BASE + (i128::from(at) * i128::from(ppb) / 1_000_000_000) as i64
    }

    #[test]
    fn the_time_between_two_measurements_is_exact_to_the_ns() {
        for ppb in [0, 90_000, -100_000] {
            let mut line = Line::default();
            for turn in 1..100 {
                assert_eq!(line.mapping(turn * TURN, 0).is_some(), turn > LEAST as u64);
                let at = turn * TURN;
                assert_eq!(line.add(at, offset(at, ppb), 0), Fits::Yes);
            }
            for later in [0, 1, 77_777_777, 1_000_000_000] {
                let now = 99 * TURN + later;
                let found = line.mapping(now, 0).unwrap();
                assert!(
                    found.offset.abs_diff(offset(now, ppb)) <= 2,
                    "{ppb} {later}"
                );
                assert!((found.rate - ppb).abs() <= 1);
                // Half a millionth of the time that passed.
                assert!(found.error <= 8 + later / 1_900_000, "{found:?}");
            }
        }
    }

    #[test]
    fn one_wrong_measurement_is_doubted_and_forgotten_and_a_jump_is_believed() {
        let mut line = Line::default();
        for turn in 1..50 {
            line.add(turn * TURN, offset(turn * TURN, 5_000), 50);
        }
        let before = line.mapping(50 * TURN, 0);
        assert_eq!(line.add(50 * TURN, BASE + 90_000, 50), Fits::No);
        assert!(!line.is_certain());
        assert_eq!(line.mapping(50 * TURN, 0), before);
        let at = 51 * TURN;
        assert_eq!(line.add(at, offset(at, 5_000), 50), Fits::Yes);
        assert!(line.is_certain());
        // Three that do not agree with each other either are no jump.
        for (turn, wrong) in [(52, 90_000_i64), (53, -400_000), (54, 3_000_000)] {
            let at = turn * TURN;
            assert_eq!(line.add(at, offset(at, 5_000) + wrong, 50), Fits::No);
        }
        let jumped = |at| offset(at, 5_000) - 700_000;
        let fits = [55, 56, 57].map(|turn| line.add(turn * TURN, jumped(turn * TURN), 50));
        assert_eq!(fits, [Fits::No, Fits::No, Fits::Jump]);
        assert_eq!(
            line.mapping(57 * TURN, 0),
            None,
            "not known well enough yet"
        );
        for turn in 58..70 {
            line.add(turn * TURN, jumped(turn * TURN), 50);
        }
        let found = line.mapping(69 * TURN, 0).unwrap();
        assert!(found.offset.abs_diff(jumped(69 * TURN)) <= 2 && line.is_certain());
    }

    /// The speed of the other clock changes slowly, by 0.1 millionth in each second.
    #[test]
    fn a_speed_that_changes_slowly_stays_within_the_error() {
        let mut line = Line::default();
        let truth = |at: u64| {
            let seconds = at as f64 / 1e9;
            BASE + (seconds * seconds * 100.0 / 2.0) as i64
        };
        for turn in 1..800 {
            let at = turn * TURN;
            assert_eq!(line.add(at, truth(at), 20), Fits::Yes, "{turn}");
            if let Some(found) = line.mapping(at + TURN, 0) {
                let off = found.offset.abs_diff(truth(at + TURN));
                assert!(off <= found.error, "{turn}: {off} {}", found.error);
            }
        }
    }

    #[test]
    fn nonsense_does_no_harm() {
        let mut line = Line::default();
        for (turn, offset) in [i64::MIN, i64::MAX, 0, i64::MIN, 5, 5, 5, 5, 5, 5]
            .into_iter()
            .enumerate()
        {
            line.add(turn as u64 * TURN + 1, offset, u64::MAX);
            line.mapping(u64::MAX, u64::MAX);
        }
        // Time does not go back.
        assert_eq!(line.add(1, 9, 0), Fits::No);
    }
}
