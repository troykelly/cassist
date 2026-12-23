// SPDX-License-Identifier: Apache-2.0
//! Follows the time that is due although the card runs a little fast or slow.
//!
//! The music is read slightly faster or slower than it was made, between its
//! samples where needed. The change is far too small to be heard as another pitch.

use crate::shared_time::SAMPLE_RATE;

/// A place in the stream: a timestamp, and a part of a frame from 0 up to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Place {
    pub(super) frame: u32,
    pub(super) part: f64,
}

impl Place {
    /// Moves on by less than 2^31 frames either way.
    pub(super) fn plus(self, frames: f64) -> Self {
        let sum = self.part + frames;
        let whole = sum.floor();
        Self {
            frame: self.frame.wrapping_add(whole as i32 as u32),
            // Rounding can make a tiny negative part a whole one.
            part: (sum - whole).min(1.0 - f64::EPSILON),
        }
    }

    /// In frames. Positive if this lies after `other`.
    pub(super) fn after(self, other: Self) -> f64 {
        f64::from(self.frame.wrapping_sub(other.frame) as i32) + self.part - other.part
    }
}

/// Per second: an error loses this part of itself, if nothing else happens.
const PULL: f64 = 0.5;
/// Per second and second. A quarter of the square of [`PULL`], so that the
/// correction settles without swinging.
const LEARN: f64 = PULL * PULL / 4.0;
/// Most by which the speed is changed: 0.1 %. Sound cards are far closer.
const MAX_CHANGE: f64 = 0.001;

/// Learns by how much the card is off, and corrects what has added up.
#[derive(Default)]
pub(super) struct Speed {
    learned: f64,
}

impl Speed {
    /// How many frames of the stream to read for each frame of the next `frames`
    /// that are written, if the stream is `behind` by so many frames.
    pub(super) fn next(&mut self, behind: f64, frames: usize) -> f64 {
        let rate = f64::from(SAMPLE_RATE);
        let change = behind * PULL / rate + self.learned;
        if change.abs() < MAX_CHANGE {
            let seconds = frames as f64 / rate;
            self.learned += behind * LEARN / rate * seconds;
        }
        1.0 + change.clamp(-MAX_CHANGE, MAX_CHANGE)
    }
}

/// The value at `part` of the way from `b` to `c`, on a smooth curve through all
/// four neighbours (Catmull-Rom). Exactly `b` if `part` is 0.
pub(super) fn between([a, b, c, d]: [f64; 4], part: f64) -> f64 {
    let first = c - a;
    let second = 2.0 * a - 5.0 * b + 4.0 * c - d;
    let third = 3.0 * (b - c) + d - a;
    b + 0.5 * part * (first + part * (second + part * third))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_wrap_and_keep_their_parts() {
        let start = Place {
            frame: u32::MAX,
            part: 0.75,
        };
        let end = start.plus(1.5);
        assert_eq!((end.frame, end.part), (1, 0.25));
        assert_eq!(end.after(start), 1.5);
        assert_eq!(start.after(end), -1.5);
        assert_eq!(end.plus(-1.5), start);
        let tiny = Place {
            frame: 5,
            part: 0.0,
        }
        .plus(-1e-300);
        assert!(tiny.frame == 4 && (0.0..1.0).contains(&tiny.part));
    }

    #[test]
    fn a_curve_meets_its_samples_and_follows_a_tone() {
        assert_eq!(between([9.0, 3.0, 5.0, -7.0], 0.0), 3.0);
        assert_eq!(between([9.0, 3.0, 5.0, -7.0], 1.0), 5.0);
        assert_eq!(between([1.0, 2.0, 3.0, 4.0], 0.25), 2.25);
        // 1 kHz at 48 kHz.
        let tone = |at: f64| (at * std::f64::consts::TAU / 48.0).sin();
        for step in 0..4_800 {
            let at = f64::from(step) / 100.0;
            let whole = at.floor();
            let near = [-1.0, 0.0, 1.0, 2.0].map(|next| tone(whole + next));
            assert!((between(near, at - whole) - tone(at)).abs() < 0.000_2);
        }
    }

    /// `card` is how much faster than it should the card runs.
    fn settle(card: f64, start: f64, blocks: usize) -> (f64, f64) {
        let mut speed = Speed::default();
        let (mut behind, mut worst) = (start, 0.0_f64);
        for block in 0..blocks {
            let change = speed.next(behind, 1_024) - 1.0;
            assert!(change.abs() <= MAX_CHANGE + 1e-12);
            // A fast card needs less of the stream for each frame it plays.
            behind -= (change + card) * 1_024.0;
            if block > blocks / 2 {
                worst = worst.max(behind.abs());
            }
        }
        (behind, worst)
    }

    #[test]
    fn a_fast_or_slow_card_is_followed_without_a_lasting_error() {
        // 85 seconds each.
        for card in [0.0, 0.000_02, -0.000_1, 0.000_3, -0.000_5] {
            for start in [0.0, 200.0, -200.0] {
                let (end, worst) = settle(card, start, 4_000);
                assert!(end.abs() < 0.01, "{card} {start}: {end}");
                assert!(worst < 1.0, "{card} {start}: {worst}");
            }
        }
    }
}
