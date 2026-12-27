// SPDX-License-Identifier: Apache-2.0
//! Asks the player again for packets that did not arrive, while there is still time.

use super::{
    buffer::{Buffer, PACKETS},
    speed::Place,
    MS,
};
use crate::{shared_time::Wanted, speaker_stream::PACKET_FRAMES};

/// A packet can overtake others. Only if so many later ones are here is it lost.
const OVERTAKEN: usize = 4;
/// 30 ms: an answer for anything sooner would come too late.
const TOO_SOON: f64 = 6.0 * PACKET_FRAMES as f64;
const TRIES: u8 = 3;
/// Between two tries for the same packet.
const PATIENCE: u64 = 60 * MS;
/// Packets asked for: so many at once, and one more every 20 ms. If more is lost, asking
/// would only make a bad network worse.
const MOST: u64 = 25;
const ONE_MORE: u64 = 20 * MS;

#[derive(Clone, Copy, Default)]
struct Asked {
    timestamp: u32,
    tries: u8,
    at: u64,
}

pub(super) struct Repair {
    asked: [Asked; PACKETS],
    /// When the allowance will be, or was, full again.
    full_at: u64,
}

impl Repair {
    pub(super) fn new() -> Self {
        Self {
            asked: [Asked::default(); PACKETS],
            full_at: 0,
        }
    }

    /// What to ask for now, if anything. `cursor` is the next frame to be written.
    pub(super) fn wanted(&mut self, buffer: &Buffer, cursor: Place, now: u64) -> Option<Wanted> {
        let mut wanted: Option<Wanted> = None;
        for (sequence, timestamp, ssrc) in buffer.missing(cursor.plus(TOO_SOON).frame, OVERTAKEN) {
            let wanted = wanted.get_or_insert(Wanted {
                ssrc,
                first: sequence,
                missing: 0,
            });
            let place = sequence.wrapping_sub(wanted.first);
            if place < 64 && self.may_ask(sequence, timestamp, now) {
                wanted.missing |= 1 << place;
            }
        }
        wanted.filter(|wanted| wanted.missing != 0)
    }

    fn may_ask(&mut self, sequence: u16, timestamp: u32, now: u64) -> bool {
        let asked = &mut self.asked[usize::from(sequence) % PACKETS];
        if asked.timestamp != timestamp {
            *asked = Asked {
                timestamp,
                ..Asked::default()
            };
        }
        let waited = asked.tries == 0 || now >= asked.at.saturating_add(PATIENCE);
        let full_at = self.full_at.max(now) + ONE_MORE;
        if asked.tries >= TRIES || !waited || full_at > now + MOST * ONE_MORE {
            return false;
        }
        self.full_at = full_at;
        asked.tries += 1;
        asked.at = now;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        rtp::{Packet, Packetizer, RtpStart},
        speaker_stream::format,
    };

    /// Number and timestamp wrap within the first packets.
    const START: RtpStart = RtpStart {
        ssrc: 3,
        sequence: u16::MAX - 4,
        timestamp: u32::MAX - 700,
    };

    fn buffer(packets: usize, missing: &[usize]) -> Buffer {
        let mut buffer = Buffer::new();
        let mut packetizer = Packetizer::new(format().unwrap(), 0, START);
        for index in 0..packets {
            let from = (index * PACKET_FRAMES) as u64;
            let pcm = [0.5; PACKET_FRAMES * 2];
            let keep = |bytes: &[u8]| {
                if !missing.contains(&index) {
                    buffer.insert(&Packet::parse(bytes).unwrap());
                }
            };
            let to = from + PACKET_FRAMES as u64;
            packetizer.push(from..to, &pcm, keep).unwrap();
        }
        buffer
    }

    fn before(packet: usize) -> Place {
        Place {
            frame: START
                .timestamp
                .wrapping_add((packet * PACKET_FRAMES) as u32),
            part: 0.0,
        }
    }

    /// The packets asked for, counted from the first one of the stream.
    fn asked(wanted: Option<Wanted>) -> Vec<usize> {
        let Some(wanted) = wanted else {
            return Vec::new();
        };
        assert_eq!(wanted.ssrc, START.ssrc);
        let first = usize::from(wanted.first.wrapping_sub(START.sequence));
        let bits = (0..64).filter(|bit| wanted.missing & (1 << bit) != 0);
        bits.map(|bit| first + bit).collect()
    }

    #[test]
    fn asks_only_for_what_is_lost_and_still_of_use() {
        // The second is needed too soon. Packet 57 may only have been overtaken.
        let buffer = buffer(60, &[2, 7, 8, 30, 57]);
        let mut repair = Repair::new();
        assert_eq!(asked(repair.wanted(&buffer, before(1), 0)), [7, 8, 30]);
        // Packet 7 begins exactly 30 ms after this.
        assert_eq!(
            asked(repair.wanted(&buffer, before(1), PATIENCE)),
            [7, 8, 30]
        );
        assert_eq!(
            asked(repair.wanted(&buffer, before(2), 2 * PATIENCE)),
            [8, 30]
        );
        // Nothing before the first packet of the stream was ever sent.
        let empty = Buffer::new();
        assert_eq!(repair.wanted(&empty, before(0), 0), None);
    }

    #[test]
    fn asks_three_times_with_a_pause() {
        let buffer = buffer(60, &[30]);
        let mut repair = Repair::new();
        let mut times = Vec::new();
        for ms in 0..1_000 {
            if repair.wanted(&buffer, before(1), ms * MS).is_some() {
                times.push(ms);
            }
        }
        assert_eq!(times, [0, 60, 120]);
    }

    #[test]
    fn asks_for_fifty_a_second_at_most() {
        // Each second another stretch of the stream, of which half is lost.
        let mut repair = Repair::new();
        let mut count = 0;
        for ms in 0..3_000_u64 {
            let first = ms as usize / 100 * 20;
            let missing: Vec<_> = (first..first + 60).filter(|index| index % 2 == 0).collect();
            if ms % 20 == 0 {
                let buffer = buffer(first + 60, &missing);
                count += asked(repair.wanted(&buffer, before(first), ms * MS)).len();
            }
        }
        // At once, and then one more every 20 ms.
        assert!((150..=175).contains(&count), "{count}");
    }
}
