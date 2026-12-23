// SPDX-License-Identifier: Apache-2.0
//! Lets the sound fade where it would break off, which is heard as a click.

use crate::speaker_stream::PACKET_FRAMES;

/// 1.3 ms: long enough against a click, too short to be noticed itself.
const FADE: u32 = 64;
const STEP: f64 = 1.0 / (FADE + 1) as f64;

/// How loud the sound is just now, from 0 to 1. It remembers what was really played,
/// because a packet can arrive after the silence for it has already begun.
#[derive(Default)]
pub(super) struct Fade(f64);

impl Fade {
    /// From here on it is silent, whatever came before.
    pub(super) fn reset(&mut self) {
        self.0 = 0.0;
    }

    /// The loudness of the frame at this timestamp, which is here itself. `whole` tells
    /// whether the packet that holds a timestamp is here. Packets begin at `edge` and at
    /// every [`PACKET_FRAMES`] before and after it.
    pub(super) fn next(&mut self, timestamp: u32, edge: u32, whole: impl Fn(u32) -> bool) -> f64 {
        let within = (timestamp.wrapping_sub(edge) as i32).rem_euclid(PACKET_FRAMES as i32);
        let left = PACKET_FRAMES as u32 - within as u32;
        let mut most = 1.0;
        if left <= FADE && !whole(timestamp.wrapping_add(left)) {
            most = f64::from(left) * STEP;
        }
        self.0 = (self.0 + STEP).min(most);
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: u32 = PACKET_FRAMES as u32;

    /// Plays `packets` packets, some of them missing, and returns the loudness of each
    /// frame. The timestamps wrap in the first one.
    fn play(packets: u32, known: u32, missing: &[u32]) -> Vec<f64> {
        let begin = u32::MAX - 99;
        let whole = |timestamp: u32| {
            let packet = timestamp.wrapping_sub(begin) / PACKET;
            packet < packets && !missing.contains(&packet)
        };
        let edge = begin.wrapping_add(known.wrapping_mul(PACKET));
        let mut fade = Fade::default();
        (0..packets * PACKET)
            .map(|frame| {
                let timestamp = begin.wrapping_add(frame);
                if whole(timestamp) {
                    fade.next(timestamp, edge, whole)
                } else {
                    fade.reset();
                    0.0
                }
            })
            .collect()
    }

    fn assert_soft(heard: &[f64]) {
        let edges = [&[0.0], heard, &[0.0]].concat();
        for pair in edges.windows(2) {
            assert!((pair[1] - pair[0]).abs() <= STEP + 1e-9, "{pair:?}");
        }
    }

    #[test]
    fn every_edge_is_soft_and_everything_else_is_at_full_loudness() {
        // Told the edge of any packet, it finds all others.
        for known in [0, 3, 0_u32.wrapping_sub(5)] {
            let heard = play(6, known, &[2]);
            assert_soft(&heard);
            let full = heard
                .iter()
                .filter(|loudness| **loudness > 1.0 - 1e-9)
                .count();
            // Two pieces, each with a fade at both ends.
            assert_eq!(full as u32, 5 * PACKET - 4 * FADE);
        }
        assert_soft(&play(1, 0, &[]));
    }
}
