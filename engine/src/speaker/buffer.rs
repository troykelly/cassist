// SPDX-License-Identifier: Apache-2.0
//! Packets of one stream that wait for their time.

use crate::{
    rtp::Packet,
    speaker_stream::{PACKET_FRAMES, PAYLOAD_TYPE},
};

/// 640 ms: more than the time by which packets are sent ahead. A power of two, so
/// that the place of a packet follows from its number across the wrap of that.
pub(super) const PACKETS: usize = 128;
const BYTES: usize = PACKET_FRAMES * 4;
const REACH: u32 = (PACKETS * PACKET_FRAMES) as u32;
/// The same as a time.
pub(super) const REACH_NS: i64 = PACKETS as i64 * 5_000_000;

struct Slot {
    timestamp: u32,
    used: bool,
    /// As they arrived: most significant byte first.
    audio: [u8; BYTES],
}

pub(super) struct Buffer {
    slots: Box<[Slot]>,
    /// Number, timestamp and stream of the latest packet.
    latest: Option<(u16, u32, u32)>,
}

impl Buffer {
    pub(super) fn new() -> Self {
        let slots = (0..PACKETS).map(|_| Slot {
            timestamp: 0,
            used: false,
            audio: [0; BYTES],
        });
        Self {
            slots: slots.collect(),
            latest: None,
        }
    }

    /// Forgets every packet without allocating the slots again.
    pub(super) fn clear(&mut self) {
        self.latest = None;
        self.slots.iter_mut().for_each(|slot| slot.used = false);
    }

    /// Timestamp of the latest packet of this stream.
    pub(super) fn latest(&self, ssrc: u32) -> Option<u32> {
        let (_, timestamp, own) = self.latest?;
        (own == ssrc).then_some(timestamp)
    }

    /// Number, timestamp and stream of each packet that is not here, oldest first. Only
    /// those that begin at `from` or later, and before the last `ahead` packets.
    pub(super) fn missing(
        &self,
        from: u32,
        ahead: usize,
    ) -> impl Iterator<Item = (u16, u32, u32)> + '_ {
        let latest = self.latest.into_iter();
        latest.flat_map(move |(sequence, timestamp, ssrc)| {
            (ahead..PACKETS).rev().filter_map(move |back| {
                let timestamp = timestamp.wrapping_sub((back * PACKET_FRAMES) as u32);
                let soon = (timestamp.wrapping_sub(from) as i32) < 0;
                let missing = !soon && self.frame(timestamp).is_none();
                missing.then(|| (sequence.wrapping_sub(back as u16), timestamp, ssrc))
            })
        })
    }

    /// Where some packet of the stream begins, and so where all others do.
    pub(super) fn edge(&self) -> Option<u32> {
        self.latest.map(|latest| latest.1)
    }

    /// Takes packets in any order. One of another stream begins anew, and so does one
    /// far from the latest: the caller takes only what is due soon, so then nothing
    /// came for a while. Returns `false` for one that is not of the agreed form.
    pub(super) fn insert(&mut self, packet: &Packet<'_>) -> bool {
        if packet.payload_type != PAYLOAD_TYPE || packet.payload.len() != BYTES {
            return false;
        }
        let ahead = |latest: u32| packet.timestamp.wrapping_sub(latest) as i32;
        let same = self
            .latest
            .filter(|latest| latest.2 == packet.ssrc && ahead(latest.1).unsigned_abs() < REACH);
        if let Some(latest) = same {
            // Same stream and within reach. The fixed 240-frame profile ties
            // the sequence to the timestamp. A step that is not a whole packet,
            // or a sequence that wraps the wrong way, is not this stream.
            let frames = PACKET_FRAMES as i32;
            let steps = ahead(latest.1).div_euclid(frames);
            if ahead(latest.1).rem_euclid(frames) != 0 || {
                let sequence = latest.0.wrapping_add(steps as u16);
                packet.sequence != sequence
            } {
                return false;
            }
        } else {
            self.slots.iter_mut().for_each(|slot| slot.used = false);
        }
        // An older packet must not lead the stream back.
        if same.is_none_or(|latest| ahead(latest.1) > 0) {
            self.latest = Some((packet.sequence, packet.timestamp, packet.ssrc));
        }
        let slot = &mut self.slots[usize::from(packet.sequence) % PACKETS];
        slot.timestamp = packet.timestamp;
        slot.used = true;
        slot.audio.copy_from_slice(packet.payload);
        true
    }

    /// One frame of S16LE stereo, if its packet is here.
    pub(super) fn frame(&self, timestamp: u32) -> Option<[u8; 4]> {
        let (sequence, latest, _) = self.latest?;
        let frames = PACKET_FRAMES as i32;
        let ahead = timestamp.wrapping_sub(latest) as i32;
        let (packets, within) = (ahead.div_euclid(frames), ahead.rem_euclid(frames));
        let slot = &self.slots[usize::from(sequence.wrapping_add(packets as u16)) % PACKETS];
        // The place can hold a packet from a whole round before.
        if !slot.used || slot.timestamp != timestamp.wrapping_sub(within as u32) {
            return None;
        }
        let [a, b, c, d] = slot.audio.as_chunks::<4>().0[within as usize];
        Some([b, a, d, c])
    }
}
