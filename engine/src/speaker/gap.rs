// SPDX-License-Identifier: Apache-2.0
//! Lets the sound fade where it would break off, which is heard as a click.

use crate::speaker_stream::PACKET_FRAMES;

/// 1.3 ms: long enough against a click, too short to be noticed itself.
pub(super) const FADE: u32 = 64;

/// How loud the frame at this timestamp is, from 0 to 1. `whole` tells whether the
/// packet that holds a timestamp is here. Packets begin at `edge` and at every
/// [`PACKET_FRAMES`] before and after it.
pub(super) fn loudness(timestamp: u32, edge: u32, whole: impl Fn(u32) -> bool) -> f64 {
    let within = (timestamp.wrapping_sub(edge) as i32).rem_euclid(PACKET_FRAMES as i32) as u32;
    let before = within + 1;
    let after = PACKET_FRAMES as u32 - within;
    let mut loudness = 1.0;
    if before <= FADE && !whole(timestamp.wrapping_sub(before)) {
        loudness *= f64::from(before) / f64::from(FADE + 1);
    }
    if after <= FADE && !whole(timestamp.wrapping_add(after)) {
        loudness *= f64::from(after) / f64::from(FADE + 1);
    }
    loudness
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: u32 = PACKET_FRAMES as u32;

    #[test]
    fn only_the_edges_of_a_gap_get_quieter() {
        // The second packet is missing. The timestamps wrap in the first one.
        let edge = u32::MAX - 99;
        let place = |frame: u32| edge.wrapping_add(frame);
        let whole = |timestamp: u32| timestamp.wrapping_sub(edge) / PACKET != 1;
        // Told the edge of any packet, it finds all others.
        for known in [
            edge,
            edge.wrapping_add(5 * PACKET),
            edge.wrapping_sub(3 * PACKET),
        ] {
            let at = |frame: u32| loudness(place(frame), known, whole);
            assert_eq!(at(0), 1.0);
            assert_eq!(at(PACKET - FADE - 1), 1.0);
            assert_eq!(at(2 * PACKET + FADE), 1.0);
            assert_eq!(at(3 * PACKET - 1), 1.0);
            for step in 0..FADE {
                let expected = f64::from(step + 1) / f64::from(FADE + 1);
                assert_eq!(at(PACKET - 1 - step), expected, "{step} before");
                assert_eq!(at(2 * PACKET + step), expected, "{step} after");
            }
        }
    }

    #[test]
    fn a_packet_alone_fades_in_and_out() {
        let whole = |timestamp: u32| timestamp < PACKET;
        let at = |frame| loudness(frame, 0, whole);
        assert!(at(0) < 0.02 && at(PACKET - 1) < 0.02);
        assert_eq!(at(PACKET / 2), 1.0);
    }
}
