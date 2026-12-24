// SPDX-License-Identifier: Apache-2.0
//! Places in the stream, between its samples too. How the time that is due is followed
//! although the card runs a little fast or slow is in [`crate::rate`].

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        rate::{Speed, MAX_CHANGE},
        shared_time::SAMPLE_RATE,
    };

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

    /// `card` is how much faster than it should the card runs.
    fn settle(card: f64, start: f64, blocks: usize) -> (f64, f64) {
        let mut speed = Speed::new(SAMPLE_RATE);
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
